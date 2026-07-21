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

const ROUNDS: usize = 8;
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
    let (model, dir) = (FakeModel::start().await, Dir::new("leak"));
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
            for message in ["hello", "flood 300", r#"call view {"path":"/etc/hosts"}"#, "fail"] {
                read(session.send(message, vec![]).await.unwrap()).await;
            }
            // Left without reading, while answering and before.
            let mut turn = session.send("hang", vec![]).await.unwrap();
            read_start(&mut turn).await;
            drop(turn);
            drop(session.send("flood 300", vec![]).await.unwrap());
            session.ask("hello", Duration::from_secs(20)).await.unwrap();
            let id = session.id().to_owned();
            drop(session);
            // Half are deleted, the others left for the engine to close.
            if index % 2 == 0 {
                engine.delete_session(&id).await.unwrap();
            }
        }
        settle().await;
        rounds.push(usage(engine.process_id()));
        println!("{} sessions open: {:?}", engine.session_count(), rounds.last().unwrap());
    }
    // By the third round the engine has reached its limit of open sessions.
    check("sessions", rounds[3], *rounds.last().unwrap());

    // A reader that never reads, with far more than may be kept for it.
    let session = engine.create_session(model.config()).await.unwrap();
    let before = usage(None);
    let turn = session.send("flood 60000", vec![]).await.unwrap();
    let mut peak = 0;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        peak = peak.max(usage(None).live);
    }
    println!("slow reader: at most {} kB on top", peak.saturating_sub(before.live) / 1024);
    assert!(peak < before.live + 64 * 1024 * 1024, "the queue has a limit");
    drop((turn, session, engine));

    let mut starts = Vec::new();
    for _ in 0..12 {
        let engine = engines.get("b", None).await.unwrap();
        let session = engine.create_session(model.config()).await.unwrap();
        session.ask("hello", Duration::from_secs(20)).await.unwrap();
        drop((session, engine));
        engines.stop_all().await;
        settle().await;
        starts.push(usage(None));
    }
    check("engines", starts[3], *starts.last().unwrap());
}
