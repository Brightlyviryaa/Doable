//! The pool of engines, with real runtime processes.

mod support;

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use rigo_agent::{
    Engine, Engines, Error, Lease,
    limits::{ENGINE_IDLE, ENGINE_MAX_AGE, SWEEP_INTERVAL},
};
use support::*;

fn process(engine: &Engine) -> u32 {
    engine.process_id().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_has_one_engine() {
    let (model, dir) = (FakeModel::start().await, Dir::new("one"));
    let engines = Arc::new(Engines::with_limit(dir.config(), 2));
    let callers: Vec<_> = (0..8)
        .map(|_| {
            let engines = engines.clone();
            tokio::spawn(async move { engines.get("a", None).await.unwrap() })
        })
        .collect();
    let mut leases = Vec::new();
    for caller in callers {
        leases.push(caller.await.unwrap());
    }
    let first = process(&leases[0]);
    assert!(leases.iter().all(|lease| process(lease) == first));
    leases[0].create_session(model.config()).await.unwrap();
    let status = engines.status();
    assert_eq!((status.len(), status[0].active_requests, status[0].session_count), (1, 8, 1));

    // Another account does not get to use it, nor to take it away.
    assert!(matches!(engines.get("a", Some("other")).await, Err(Error::Busy)));
    drop(leases);
    assert_eq!(process(&engines.get("a", None).await.unwrap()), first);
    let other = engines.get("a", Some("other")).await.unwrap();
    assert_ne!(process(&other), first);
    gone(first).await;

    assert!(engines.running("b").is_none());
    assert_eq!(process(&engines.running("a").unwrap()), process(&other));
    let last = process(&other);
    drop((other, engines));
    gone(last).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn unused_engines_make_room() {
    let dir = Dir::new("full");
    let engines = Engines::with_limit(dir.config(), 2);
    let a = engines.get("a", None).await.unwrap();
    let b = process(&engines.get("b", None).await.unwrap());
    let c = engines.get("c", None).await.unwrap();
    assert!(!is_running(b), "never more than two processes");
    assert!(engines.running("b").is_none());
    assert!(matches!(engines.get("d", None).await, Err(Error::Busy)));
    let (a_process, c_process) = (process(&a), process(&c));

    // Stopping does not wait for whoever still holds a lease.
    engines.evict("a").await;
    assert!(!a.is_alive() && !is_running(a_process));
    drop(a);
    within(30, engines.shut_down()).await;
    assert!(!is_running(c_process));
    assert!(matches!(engines.get("a", None).await, Err(Error::Stopped)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_engine_is_replaced_once() {
    let dir = Dir::new("retry");
    let engines = Arc::new(Engines::with_limit(dir.config(), 2));
    let busy = engines.get("a", None).await.unwrap();
    let first = process(&busy);
    let tries = Arc::new(AtomicUsize::new(0));
    let (shared, counter) = (engines.clone(), tries.clone());
    let retried = tokio::spawn(async move {
        let work = |engine: Lease| {
            let first = counter.fetch_add(1, Ordering::Relaxed) == 0;
            async move {
                if first {
                    return Err(Error::Failed("401 Unauthorized".into()));
                }
                Ok(process(&engine))
            }
        };
        shared.with_retry("a", None, work).await.map(|(process, _)| process)
    });
    let second = retried.await.unwrap().unwrap();
    assert_ne!(first, second);
    assert!(busy.is_alive(), "others are not disturbed");
    drop(busy);
    gone(first).await;

    tries.store(0, Ordering::Relaxed);
    let work = async |_: Lease| {
        tries.fetch_add(1, Ordering::Relaxed);
        Err::<(), _>(Error::Failed("no such model".into()))
    };
    assert!(engines.with_retry("a", None, work).await.is_err());
    assert_eq!(tries.load(Ordering::Relaxed), 1);
    engines.stop_all().await;
    assert!(!is_running(second));
}

#[tokio::test]
async fn idle_old_and_dead_engines_are_let_go() {
    let dir = Dir::new("sweep");
    let engines = Engines::with_limit(dir.config(), 2);
    let skip = async |time: Duration| {
        tokio::time::pause();
        tokio::time::advance(time).await;
        tokio::time::resume();
    };
    let idle = process(&engines.get("a", None).await.unwrap());
    let used = engines.get("b", None).await.unwrap();
    skip(ENGINE_IDLE + SWEEP_INTERVAL).await;
    gone(idle).await;
    assert_eq!(engines.status().len(), 1);

    // An old engine is kept while it is used.
    skip(ENGINE_MAX_AGE).await;
    let old = process(&used);
    assert_eq!(process(&engines.get("b", None).await.unwrap()), old);
    drop(used);
    let new = engines.get("b", None).await.unwrap();
    assert_ne!(process(&new), old);

    let killed = process(&new).to_string();
    assert!(std::process::Command::new("kill").args(["-9", &killed]).status().unwrap().success());
    within(10, async {
        while new.is_alive() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let fresh = engines.get("b", None).await.unwrap();
    assert!(fresh.is_alive());

    // Without a tokio runtime there is no clean stop, but nothing is left.
    let last = process(&fresh);
    std::thread::spawn(move || drop((new, fresh, engines))).join().unwrap();
    gone(last).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_nobody_waits_for_leaves_nothing() {
    let dir = Dir::new("cancel");
    let engines = Engines::with_limit(dir.config(), 1);
    for wait in [5, 20, 60, 120, 250] {
        let start = engines.get("a", None);
        let _ = tokio::time::timeout(Duration::from_millis(wait), start).await;
    }
    let engine = within(30, engines.get("a", None)).await.unwrap();
    let process = process(&engine);
    drop(engine);
    engines.shut_down().await;
    gone(process).await;
    let state = dir.path("state");
    within(10, async {
        loop {
            let all = std::process::Command::new("ps").args(["-axo", "pid=,ppid=,command="]).output();
            let all = String::from_utf8_lossy(&all.unwrap().stdout).into_owned();
            if !all.lines().any(|line| line.contains(&state)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_start_is_not_kept() {
    let dir = Dir::new("broken");
    let mut config = dir.config();
    config.program = Some(dir.0.join("missing"));
    let engines = Engines::with_limit(config, 1);
    for _ in 0..3 {
        assert!(engines.get("a", None).await.is_err());
        assert!(engines.status().is_empty());
    }
}
