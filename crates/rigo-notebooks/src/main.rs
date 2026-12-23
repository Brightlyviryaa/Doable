//! `rigo-notebooks` serves over HTTP. With `--stdio` it also serves over standard
//! input and output, or, when it already runs at that port or at the address that
//! follows, only passes messages on to it.

use std::{collections::HashMap, env, error::Error, path::PathBuf, sync::Arc, time::Duration};

use reqwest::Url;
use rigo_common::secrets::repo_root;
use rigo_notebooks::{
    browser::Google, http::router, jobs::Jobs, limits::{MAX_CALLS, SWEEP}, people::People, pipe::{Answers, serve},
    tools::App, work::Work,
};
use tokio::{
    io::{BufReader, stdin, stdout},
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::Semaphore,
    time::{MissedTickBehavior, interval},
};
use tracing_subscriber::EnvFilter;

type Outcome = Result<(), Box<dyn Error>>;

/// What is set for this server, also in `.env`. The rest of that file is not read
/// into the environment, which Chrome gets as well.
fn settings() -> HashMap<String, String> {
    let file = dotenvy::from_path_iter(repo_root().join(".env")).into_iter().flatten().flatten();
    let all = file.chain(env::vars_os().filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?))));
    all.filter(|(name, value)| name.starts_with("NOTEBOOKLM_") && !value.is_empty()).collect()
}

async fn run(is_piped: bool) -> Outcome {
    let settings = settings();
    let or = |name: &str, usual: &str| settings.get(name).map_or(usual, String::as_str).to_owned();
    let port: u16 = or("NOTEBOOKLM_PORT", "3001").parse().map_err(|error| format!("NOTEBOOKLM_PORT: {error}"))?;
    let host = or("NOTEBOOKLM_HOST", "127.0.0.1");
    let here = format!("http://127.0.0.1:{port}");
    let listener = match TcpListener::bind((host.as_str(), port)).await {
        Err(error) if is_piped && error.kind() == std::io::ErrorKind::AddrInUse => return pass_on(&here).await,
        listener => listener.map_err(|error| format!("cannot use port {port}: {error}"))?,
    };
    let folder = settings.get("NOTEBOOKLM_DATA_DIR").map(PathBuf::from);
    let folder = folder.unwrap_or_else(|| repo_root().join(".doable-data/notebooklm"));
    let base = or("NOTEBOOKLM_URL", "https://notebooklm.google.com");
    // Another one than Google's is for tests.
    let own = Url::parse(&base)?.host_str().unwrap_or_default().to_owned();
    let sites = vec!["google.com".into(), "googleusercontent.com".into(), own];
    let work = Work {
        google: Google::new(&base),
        pictures: "googleusercontent.com".into(),
        settle: Duration::from_secs(10),
        look: Duration::from_secs(10),
    };
    let app = Arc::new(App {
        people: People::new(sites),
        work: Arc::new(work),
        jobs: Arc::new(Jobs::new(folder.join("infographics"))),
        public: or("NOTEBOOKLM_PUBLIC_URL", &here).trim_end_matches('/').to_owned(),
        calls: Semaphore::new(MAX_CALLS),
    });
    if !rigo_chrome::is_installed() {
        tracing::warn!("Chrome is not installed, which this server cannot do without");
    }
    let is_local = listener.local_addr()?.ip().is_loopback();
    tracing::info!("listening on {}", listener.local_addr()?);

    let sweeper = app.clone();
    tokio::spawn(async move {
        let mut sweep = interval(SWEEP);
        sweep.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            sweep.tick().await;
            sweeper.sweep();
        }
    });
    let piped = async {
        if is_piped {
            serve(Arc::new(Answers::Own(app.clone())), BufReader::new(stdin()), stdout()).await
        } else {
            std::future::pending().await
        }
    };
    let served = tokio::select! {
        served = axum::serve(listener, router(app.clone(), is_local)) => served,
        served = piped => served,
        _ = stopped() => Ok(()),
    };
    app.work.google.stop().await;
    Ok(served?)
}

async fn stopped() {
    let Ok(mut terminate) = signal(SignalKind::terminate()) else { return std::future::pending().await };
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

async fn pass_on(url: &str) -> Outcome {
    // Doable says who uses it.
    let answers = Arc::new(Answers::of(url, env::var("NOTEBOOKLM_USER").ok())?);
    tokio::select! {
        served = serve(answers, BufReader::new(stdin()), stdout()) => Ok(served?),
        _ = stopped() => Ok(()),
    }
}

fn main() -> Outcome {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        // Standard output is for messages.
        .with_writer(std::io::stderr)
        .init();
    let args: Vec<_> = env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let outcome = runtime.block_on(async {
        match args[..] {
            [] => run(false).await,
            ["--stdio"] => run(true).await,
            ["--stdio", url] => pass_on(url).await,
            _ => Err("usage: rigo-notebooks [--stdio [address]]".into()),
        }
    });
    // Standard input is read on a thread that cannot be interrupted.
    runtime.shutdown_background();
    outcome
}
