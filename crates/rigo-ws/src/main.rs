use std::env::{self, var};
use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rigo_ws::limits::{DB_CONNECTIONS, DEFAULT_MAX_CONNECTIONS, PERSIST_INTERVAL, ROOM_GRACE, SWEEP_INTERVAL};
use rigo_ws::{App, api, auth, db, http, registry, secrets, spans};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Semaphore;
use tokio::time::{MissedTickBehavior, interval, timeout};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

fn or(name: &str, default: &str) -> String {
    var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn main() -> Result<(), Box<dyn Error>> {
    // Before any thread starts: this changes the process environment.
    let env_file = secrets::repo_root().join(".env");
    let _ = dotenvy::from_path(&env_file);

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    if var("NODE_ENV").is_ok_and(|v| v == "production") {
        secrets::check_env_file(&env_file);
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(serve())
}

async fn serve() -> Result<(), Box<dyn Error>> {
    let production = var("NODE_ENV").is_ok_and(|v| v == "production");
    let internal_secret = secrets::resolve("INTERNAL_SECRET", production)?;
    let db = match var("DATABASE_URL") {
        Ok(url) => Some(db::pool(&url, DB_CONNECTIONS).map_err(|e| format!("DATABASE_URL: {e}"))?),
        Err(_) => {
            tracing::warn!("DATABASE_URL is not set; nobody will be able to join a room");
            None
        }
    };
    let projects = match var("DOABLE_PROJECTS_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => env::current_dir()?.join("projects"),
    };
    let origins = var("WS_ALLOWED_ORIGINS")
        .or_else(|_| var("CORS_ORIGINS"))
        .unwrap_or_default();
    let max_connections = match var("WS_MAX_CONNECTIONS") {
        Ok(n) => n.parse().map_err(|e| format!("WS_MAX_CONNECTIONS: {e}"))?,
        Err(_) => DEFAULT_MAX_CONNECTIONS,
    };

    let grace = match var("WS_ROOM_GRACE_SECS") {
        Ok(n) => Duration::from_secs(n.parse().map_err(|e| format!("WS_ROOM_GRACE_SECS: {e}"))?),
        Err(_) => ROOM_GRACE,
    };

    let app = Arc::new(App {
        rooms: registry::Registry::new(projects, grace),
        api: api::Api::new(
            or("API_URL", "http://localhost:4000"),
            internal_secret.clone(),
        )?,
        tracer: spans::Tracer::from_env(db.clone()),
        db,
        tokens: auth::Tokens::new(
            &secrets::resolve("JWT_SECRET", production)?,
            &or("JWT_ISSUER", "doable"),
        )?,
        internal_secret,
        allowed_origins: origins
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect(),
        production,
        slots: Arc::new(Semaphore::new(max_connections)),
        max_connections,
        shutdown: CancellationToken::new(),
    });

    let port: u16 = or("WS_PORT", "4001")
        .parse()
        .map_err(|e| format!("WS_PORT: {e}"))?;
    let listener = TcpListener::bind((or("WS_HOST", "127.0.0.1"), port)).await?;
    tracing::info!("listening on {}", listener.local_addr()?);

    let background = app.clone();
    tokio::spawn(async move {
        let mut persist = interval(PERSIST_INTERVAL);
        persist.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            persist.tick().await;
            background.rooms.persist().await;
        }
    });
    let background = app.clone();
    tokio::spawn(async move {
        let mut sweep = interval(SWEEP_INTERVAL.min(grace.max(Duration::from_secs(1))));
        sweep.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            sweep.tick().await;
            background.rooms.sweep().await;
        }
    });

    let mut terminate = signal(SignalKind::terminate())?;
    let shutdown = app.shutdown.clone();
    axum::serve(listener, http::router(app.clone()))
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            shutdown.cancel();
        })
        .await?;

    // Let connections finish what they are applying, then save it.
    let all = u32::try_from(app.max_connections).unwrap_or(u32::MAX);
    let _ = timeout(Duration::from_secs(5), app.slots.acquire_many(all)).await;
    app.rooms.persist().await;
    tracing::info!("stopped");
    Ok(())
}
