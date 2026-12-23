//! `rigo-api` serves the API. `rigo-api migrate [folder...]` updates the database.

use std::{
    env::{args_os, var},
    error::Error,
    ffi::OsString,
    net::SocketAddr,
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
};

use rigo_api::{
    App, actions::Actions, apart, apps,
    auth::Auth,
    cloudflare::Cloudflare,
    database::Databases,
    db::Db,
    deploy::{self, Publishing},
    gemini::Gemini,
    http::Cors,
    integrations::Integrations,
    mcp::Mcp,
    limits::{CADDY_TIMEOUT, STOP_TIMEOUT},
    live::Live,
    mail::{self, Hosts, Mail, Service},
    migrate,
    newcomers,
    pictures::Pictures,
    preset,
    preview::Previews,
    providers::Ai,
    rate::Limiter,
    routes::{self, Notebooks},
    sandbox::Sandbox,
    sites::{Caddy, Sites},
    spans::{self, Spans},
    stripe::Stripe,
    turn::{self, Turns},
    vault::Vault,
};
use rigo_agent::{Engines, engine::EngineConfig};
use rigo_common::{auth::Tokens, db, secrets};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::{Mutex, watch},
    time::timeout,
};
use tracing_subscriber::EnvFilter;

type Outcome = Result<ExitCode, Box<dyn Error + Send + Sync>>;

fn or(name: &str, default: &str) -> String {
    var(name).ok().filter(|value| !value.is_empty()).unwrap_or_else(|| default.to_owned())
}

fn main() -> Outcome {
    let args: Vec<_> = args_os().skip(1).collect();
    if let [command, task] = &args[..]
        && command == "apart"
    {
        apart::here(&task.to_string_lossy())?;
        return Ok(ExitCode::SUCCESS);
    }
    // Before any thread starts: this changes the process environment.
    let _ = dotenvy::from_path(secrets::repo_root().join(".env"));
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    match args.first().and_then(|arg| arg.to_str()) {
        None => runtime.block_on(serve()),
        Some("migrate") => runtime.block_on(update(&args[1..])),
        Some(_) => {
            eprintln!("usage: rigo-api\n       rigo-api migrate [folder...]");
            Ok(ExitCode::from(2))
        }
    }
}

async fn update(folders: &[OsString]) -> Outcome {
    let url = var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
    let mut folders: Vec<PathBuf> = folders.iter().map(PathBuf::from).collect();
    if folders.is_empty() {
        let root = secrets::repo_root();
        folders = ["packages/db/migrations", "services/api/src/db/migrations"].map(|path| root.join(path)).into();
    }
    let folders: Vec<_> = folders.iter().map(PathBuf::as_path).collect();
    let mut client = db::pool(&url, 1)?.get().await?;
    match migrate::run(&mut client, &folders).await? {
        0 => println!("Database is up to date."),
        count => println!("Applied {count} migration(s)."),
    }
    Ok(ExitCode::SUCCESS)
}

fn vault(production: bool) -> Result<Vault, Box<dyn Error + Send + Sync>> {
    let passphrase = match or("ENCRYPTION_KEY", "") {
        key if !key.is_empty() => key,
        _ if production => return Err("ENCRYPTION_KEY is required".into()),
        // What was encrypted before has it too.
        _ => "doable-dev-encryption-key".into(),
    };
    let kek = or("DOABLE_KEK", "");
    if kek.is_empty() {
        return Err("DOABLE_KEK is not set. Make one with: openssl rand -base64 32".into());
    }
    Vault::new(passphrase, Some(&kek), or("DOABLE_ENVELOPE_ENCRYPTION", "0") == "1")
}

/// Without a key, plans and credits are free.
fn stripe() -> Result<Option<Stripe>, reqwest::Error> {
    let key = or("STRIPE_SECRET_KEY", "");
    if key.is_empty() {
        return Ok(None);
    }
    let prices = [("pro", "monthly"), ("pro", "yearly"), ("business", "monthly"), ("business", "yearly")];
    let price = |(plan, interval): (&'static str, &'static str)| {
        let name = format!("STRIPE_{plan}_{interval}_PRICE_ID").to_uppercase();
        (plan, interval, or(&name, ""))
    };
    let secret = or("STRIPE_WEBHOOK_SECRET", "");
    if secret.is_empty() {
        tracing::warn!("STRIPE_WEBHOOK_SECRET is not set, so payments are not noticed");
    }
    Stripe::new("https://api.stripe.com", key, secret, prices.map(price).into()).map(Some)
}

fn mail(secret: &str) -> Result<Mail, reqwest::Error> {
    let first = |names: [&str; 2], default: &str| or(names[0], &or(names[1], default));
    let google = (or("GOOGLE_CLIENT_ID", ""), or("GOOGLE_CLIENT_SECRET", ""));
    let texts = [
        or("EMAIL_FROM", "Doable <noreply@doable.me>"),
        first(["API_URL", "NEXT_PUBLIC_API_URL"], "http://localhost:4000"),
        or("NEXT_PUBLIC_APP_URL", "http://localhost:3000"),
    ];
    let google = Some(google).filter(|(id, secret)| !id.is_empty() && !secret.is_empty());
    Mail::new(Hosts::default(), Service::from_env(), google, texts, secret)
}

/// Everybody on this machine can read what is secret in it.
fn check_environment() {
    use std::os::unix::fs::PermissionsExt;
    let file = secrets::repo_root().join(".env");
    if std::fs::metadata(&file).is_ok_and(|about| about.permissions().mode() & 0o044 != 0) {
        tracing::warn!("other users can read {}: chmod 600 it", file.display());
    }
}

async fn serve() -> Outcome {
    let production = var("NODE_ENV").is_ok_and(|value| value == "production");
    if production {
        check_environment();
    }
    let number = |name: &str, default: &str| {
        or(name, default).parse::<u16>().map_err(|error| format!("{name}: {error}"))
    };
    let port = number("API_PORT", "4000")?;
    let url = var("DATABASE_URL").map_err(|_| "DATABASE_URL is required")?;
    let connections = number("DATABASE_POOL_SIZE", "20")?.max(1);
    let projects = match or("DOABLE_PROJECTS_DIR", "") {
        path if path.is_empty() => secrets::repo_root().join("services/api/projects"),
        path => std::path::absolute(path)?,
    };
    let thumbnails = match or("DOABLE_THUMBNAILS_DIR", "") {
        path if path.is_empty() => secrets::repo_root().join("services/api/thumbnails"),
        path => std::path::absolute(path)?,
    };
    let data = match or("DATA_DIR", "") {
        path if path.is_empty() => secrets::repo_root().join("services/api/data"),
        path => std::path::absolute(path)?,
    };
    let internal_secret = secrets::resolve("INTERNAL_SECRET", production)?;
    let (jwt_secret, issuer) = (secrets::resolve("JWT_SECRET", production)?, or("JWT_ISSUER", "doable"));
    let previews = Arc::new(Previews::new(port, 3100));
    let packages = secrets::repo_root().join("services/api");
    let mcp = Mcp::from_env(production)?;
    let app = Arc::new(App {
        db: Db::new(db::pool(&url, connections.into()).map_err(|error| format!("DATABASE_URL: {error}"))?),
        tokens: Tokens::new(&jwt_secret, &issuer)?,
        project_tokens: Tokens::new(&or("PROJECT_JWT_SECRET", &jwt_secret), &issuer)?,
        live: Live::new(&or("WS_INTERNAL_URL", "http://localhost:4001"), &internal_secret)?,
        cors: Cors::from_env(production),
        limiter: Limiter::from_env(),
        calls: apps::limiter(),
        vault: vault(production)?,
        sandbox: Sandbox::new(rigo_vault::Host::current()),
        production,
        projects: projects.clone(),
        made: data.join("integration-files"),
        skills: match or("DOABLE_SKILLS_DIR", "") {
            path if path.is_empty() => data.join("skills"),
            path => std::path::absolute(path)?,
        },
        // This is there even after a new version has taken its place.
        program: match "/proc/self/exe" {
            here if std::path::Path::new(here).exists() => here.into(),
            _ => std::env::current_exe()?.to_string_lossy().into_owned(),
        },
        artifacts: data.join("artifacts"),
        thumbnails,
        sites: Sites {
            target: var("CLOUDFLARE_TUNNEL_ID").ok().filter(|id| !id.is_empty()).map(|id| format!("{id}.cfargotunnel.com")),
            folder: or("SITES_DIR", "/data/sites"),
            domain: or("DOABLE_DOMAIN", "doable.me"),
            api_port: port,
            caddyfile: or("CADDYFILE_PATH", "/etc/caddy/Caddyfile").into(),
            reload: ["systemctl", "reload", "caddy"].map(str::to_owned).into(),
            prefix: or("PUBLISH_SUBDOMAIN_PREFIX", ""),
            caddy: Some(Caddy {
                client: reqwest::Client::builder().no_proxy().timeout(CADDY_TIMEOUT).build()?,
                url: or("CADDY_ADMIN_URL", "http://127.0.0.1:2019").trim_end_matches('/').into(),
            }),
            lock: Mutex::default(),
            publishing: Publishing::from_env(&or("DOABLE_DOMAIN", "doable.me"), port),
            servers: Mutex::default(),
            logs: data.join("servers"),
        },
        integrations: Integrations::from_env()?,
        actions: Actions::new(packages.clone(), mcp.is_private(), or("PUBLIC_URL", &or("API_URL", "http://127.0.0.1:4000"))),
        spans: Spans::from_env(),
        mcp,
        notebooks: Notebooks::new(&or("NOTEBOOKLM_SERVICE_URL", "http://127.0.0.1:3001"))?,
        cloudflare: Cloudflare::new(
            "https://api.cloudflare.com/client/v4",
            ["CF_API_TOKEN", "CF_ZONE_ID", "CLOUDFLARED_TUNNEL_ID", "DOABLE_DOMAIN"].map(|name| or(name, "")),
        )?,
        chats: rigo_api::routes::Chats::from_env(),
        ai: Ai::new("https://api.github.com", Engines::new(EngineConfig::from_env()?), secrets::resolve("ENCRYPTION_KEY", production)?)?,
        gemini: Gemini::start("https://generativelanguage.googleapis.com").await?,
        turns: Turns::from_env(),
        databases: Databases::new(previews.clone(), projects.clone(), packages.join("node_modules/@electric-sql/pglite")),
        previews,
        pictures: Pictures::default(),
        mail: mail(&internal_secret)?,
        auth: Auth::from_env(production)?,
        builtins: newcomers::builtins_from_env(&or("NOTEBOOKLM_SERVICE_URL", "http://127.0.0.1:3001")),
        internal_secret,
        stripe: stripe()?,
    });

    let listener = TcpListener::bind((or("API_HOST", "127.0.0.1"), port)).await?;
    tracing::info!("listening on {}", listener.local_addr()?);

    app.sandbox.check(&app).await?;
    if let Err(error) = turn::clean_up(&app).await {
        tracing::warn!("chats of the last time are still marked as running: {error:#}");
    }
    preset::provider_from_env(&app).await;
    tokio::spawn(spans::work(app.clone()));
    tokio::spawn(newcomers::check_builtins(app.clone()));
    tokio::spawn(routes::artifacts::forget_old(app.artifacts.clone()));
    tokio::spawn(routes::picture_new(app.clone()));
    tokio::spawn(deploy::server::watch(app.clone()));
    let letters = tokio::spawn(mail::work(app.clone()));

    let (stop, mut stopping) = watch::channel(false);
    let router = routes::router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let mut server = tokio::spawn(
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = stopping.wait_for(|stop| *stop).await;
            })
            .into_future(),
    );

    let mut terminate = signal(SignalKind::terminate())?;
    let code = tokio::select! {
        _ = terminate.recv() => ExitCode::SUCCESS,
        _ = tokio::signal::ctrl_c() => ExitCode::SUCCESS,
        result = &mut server => {
            tracing::error!("stopped serving: {result:?}");
            ExitCode::FAILURE
        }
    };
    stop.send_replace(true);
    // Browsers wait for their end.
    app.turns.stop_all().await;
    app.previews.stop_all().await;
    app.databases.stop_all().await;
    app.pictures.stop().await;
    app.actions.runner.stop().await;
    if !server.is_finished() {
        let _ = timeout(STOP_TIMEOUT, server).await;
    }
    // What is being sent is tried again later.
    letters.abort();
    app.ai.engines.shut_down().await;
    tracing::info!("stopped");
    Ok(code)
}
