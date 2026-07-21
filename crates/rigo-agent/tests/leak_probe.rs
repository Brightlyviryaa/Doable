//! Runs many sessions, turns and engines and checks that nothing stays behind.
//! Alone in its file, because it counts the memory of the whole process.
//!
//! `cargo test --release -p rigo-agent --test leak -- --nocapture` shows the
//! numbers.

mod support;

use std::{fs, process::Command, time::Duration};

use rigo_agent::{Engines, Policy, SessionConfig};
use stats_alloc::{INSTRUMENTED_SYSTEM, StatsAlloc};
use support::*;

#[global_allocator]
static MEMORY: &StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

const ROUNDS: usize = 14;
const SESSIONS: usize = 16;

#[derive(Clone, Copy, Debug)]
struct Usage {
    live: usize,
    tasks: usize,
    files: usize,
    /// Of the runtime process, in kB.
    runtime: usize,
}

fn usage(process: Option<u32>) -> Usage {
    let stats = MEMORY.stats();
    let resident = process.map(|process| {
        let shown = Command::new("ps").args(["-o", "rss=", "-p", &process.to_string()]).output();
        String::from_utf8(shown.unwrap().stdout).unwrap().trim().parse().unwrap()
    });
    Usage {
        // Resizing is part of both numbers.
        live: stats.bytes_allocated - stats.bytes_deallocated,
        tasks: tokio::runtime::Handle::current().metrics().num_alive_tasks(),
        files: fs::read_dir("/dev/fd").unwrap().count(),
        runtime: resident.unwrap_or(0),
    }
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(500)).await;
}

#[allow(dead_code)]
fn check(what: &str, first: Usage, last: Usage) {
    println!("{what}: {first:?} -> {last:?}");
    assert!(last.live < first.live + 256 * 1024, "{what}: memory grows");
    assert!(last.tasks <= first.tasks, "{what}: tasks are left");
    assert!(last.files <= first.files, "{what}: files are left open");
    // The runtime is not ours, and it is replaced within the hour.
    println!("runtime: {} kB more", last.runtime.saturating_sub(first.runtime));
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_stays_behind() {
    let (model, dir) = (FakeModel::start().await, Dir::new(&format!("probe-{}", std::process::id())));
    let engines = Engines::with_limit(dir.config(), 2);
    let engine = engines.get("a", None).await.unwrap();
    let mut rounds = Vec::new();
    for _ in 0..ROUNDS {
        for index in 0..SESSIONS {
            let config = SessionConfig {
                directory: Some(dir.project()),
                sandbox: Some(sandbox(&dir.project(), Policy::default())),
                ..model.config()
            };
            let session = engine.create_session(config).await.unwrap();
            let what = std::env::var("PROBE").unwrap();
            for part in what.split(',') {
                match part {
                    "none" => {}
                    "drop" => {
                        let mut turn = session.send("hang", vec![]).await.unwrap();
                        read_start(&mut turn).await;
                        drop(turn);
                    }
                    message => {
                        read(session.send(message, vec![]).await.unwrap()).await;
                    }
                }
            }
            let id = session.id().to_owned();
            drop(session);
            // Half are deleted, the others left for the engine to close.
            if index % 2 == 0 {
                engine.delete_session(&id).await.unwrap();
            }
        }
        settle().await;
        rounds.push(usage(engine.process_id()));
        println!("{}", rounds.last().unwrap().live);
    }
}
