//! A running API with a database of its own.

#![allow(dead_code)]

use std::{
    env::var,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, Method, RequestBuilder};
use rigo_api::{App, Shared, actions::Actions, auth::{Auth, Limits}, cloudflare::Cloudflare, db::Db, gemini::Gemini, http::Cors, integrations::Integrations, live::Live, mail::{Hosts, Mail}, mcp::Mcp, migrate, newcomers::builtins, providers::Ai, rate::Limiter, routes, sites::Sites, social, spans::{Level, Spans}, stripe::Stripe, turn::Turns, vault::Vault};
use rigo_agent::{Engines, engine::EngineConfig};
use rigo_common::{auth::Tokens, db};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::{Mutex, mpsc}};

const JWT_SECRET: &str = "0123456789abcdef0123456789abcdef0123";
/// `0123456789abcdef` twice.
const KEK: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
pub const STRIPE_SECRET: &str = "whsec_test";
const INTERNAL_SECRET: &str = "internal-test-secret";

/// A token for one of the people in `seed.sql`, or one that must not work.
pub fn token(user: &str) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let id = |last: char| format!("00000000-0000-4000-8000-00000000000{last}");
    let first = user.chars().next().unwrap();
    let mut claims = json!({
        "sub": id(first), "email": format!("{user}@example.com"), "iss": "doable", "iat": now, "exp": now + 900,
    });
    let mut secret = JWT_SECRET;
    match user {
        // What runs in the preview of the shop, which ani has open.
        "app" => {
            claims = json!({
                "projectId": "20000000-0000-4000-8000-000000000001", "workspaceId": "10000000-0000-4000-8000-000000000001",
                "userId": id('a'), "kind": "connector-proxy", "iat": now, "exp": now + 900,
            });
        }
        "ani" | "budi" | "cici" | "dodi" => {}
        "expired" => claims["exp"] = 1000.into(),
        "forged" => secret = "another secret",
        "refresh" => {
            claims.as_object_mut().unwrap().remove("email");
        }
        "notuuid" => claims["sub"] = "someone".into(),
        "mfa" => {
            claims["sub"] = id('a').into();
            claims["purpose"] = "mfa_challenge".into();
        }
        _ => panic!("nobody is called {user}"),
    }
    encode(&Header::default(), &claims, &EncodingKey::from_secret(secret.as_bytes()).unwrap()).unwrap()
}

pub struct Service {
    client: Client,
    url: String,
    pub db: Db,
    /// Not while recording.
    pub app: Option<Shared>,
    /// The server's address and the database to remove, unless it was given.
    own: Option<(String, String)>,
    /// What Caddy would read.
    pub caddyfile: PathBuf,
    /// Where the files of projects are.
    pub projects: PathBuf,
    /// What the WebSocket server was told.
    pub messages: mpsc::Receiver<Value>,
}

pub async fn listen(address: &str, router: Router) -> SocketAddr {
    let listener = TcpListener::bind(address).await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = router.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(axum::serve(listener, router).into_future());
    address
}

async fn receive(State(sender): State<mpsc::Sender<Value>>, headers: HeaderMap, Json(message): Json<Value>) {
    assert_eq!(headers["x-internal-secret"], INTERNAL_SECRET);
    sender.send(message).await.unwrap();
}

/// Tests run at the same time, each with servers of its own.
fn next_ports() -> u16 {
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(3300);
    NEXT.fetch_add(101, std::sync::atomic::Ordering::Relaxed)
}

/// Makes a folder with packages of services, which are all the same.
pub fn services(folder: &Path) -> PathBuf {
    for name in ["openai", "slack", "supabase", "elevenlabs"] {
        let package = folder.join("node_modules/@activepieces").join(format!("piece-{name}"));
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("index.js"), include_str!("../service.js")).unwrap();
    }
    std::fs::write(folder.join("package.json"), "{}").unwrap();
    folder.to_owned()
}

impl Service {
    pub async fn start() -> Option<Self> {
        Self::with(None).await
    }

    /// Writes secrets as `envelope_v1`.
    pub async fn with_envelopes() -> Option<Self> {
        Self::build(None, true, None, "", None).await
    }

    pub async fn with_stripe(stripe: Router) -> Option<Self> {
        let url = format!("http://{}", listen("127.0.0.1:0", stripe).await);
        let prices = vec![("pro", "monthly", "price_pro".into()), ("business", "yearly", "price_business".into())];
        let stripe = Stripe::new(&url, "sk_test".into(), STRIPE_SECRET.into(), prices).unwrap();
        Self::build(None, false, Some(stripe), "", None).await
    }

    pub async fn with_github(url: &str) -> Option<Self> {
        Self::build(None, false, None, url, None).await
    }

    /// `None` when there is no database to use.
    pub async fn with(limiter: Option<Limiter>) -> Option<Self> {
        Self::build(limiter, false, None, "", None).await
    }

    /// With the real runtime for the AI, which keeps its conversations in a folder.
    pub async fn with_ai(state: &Path) -> Option<Self> {
        Self::build(None, false, None, "", Some(state)).await
    }

    async fn build(limiter: Option<Limiter>, envelope: bool, stripe: Option<Stripe>, github: &str, ai: Option<&Path>) -> Option<Self> {
        let Ok(server) = var("TEST_DATABASE_URL") else {
            assert!(var("CI").is_err(), "TEST_DATABASE_URL is not set");
            eprintln!("skipped: TEST_DATABASE_URL is not set");
            return None;
        };
        let (sender, messages) = mpsc::channel(64);
        let ws = Router::new().route("/internal/broadcast", post(receive)).with_state(sender);
        let client = Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(20)).build().unwrap();
        if let Ok(url) = var("RECORD_URL") {
            listen("127.0.0.1:4998", ws).await;
            let db = Db::new(db::pool(&server, 2).unwrap());
            return Some(Self { client, url, db, app: None, own: None, messages, caddyfile: "/dev/null".into(), projects: var("DOABLE_PROJECTS_DIR").unwrap().into() });
        }

        let name = format!("rigo_test_{}", uuid::Uuid::new_v4().simple());
        let admin = db::pool(&server, 1).unwrap().get().await.expect("cannot reach the test database");
        admin.batch_execute(&format!("CREATE DATABASE {name}")).await.unwrap();
        let (base, _) = server.rsplit_once('/').unwrap();
        let pool = db::pool(&format!("{base}/{name}"), 10).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let folders = ["packages/db/migrations", "services/api/src/db/migrations"].map(|path| root.join(path));
        let folders: Vec<_> = folders.iter().map(|path| path.as_path()).collect();
        let mut connection = pool.get().await.unwrap();
        connection.batch_execute(&std::fs::read_to_string(root.join("deployment/docker/init.sql")).unwrap()).await.unwrap();
        assert!(migrate::run(&mut connection, &folders).await.unwrap() > 100);
        assert_eq!(migrate::run(&mut connection, &folders).await.unwrap(), 0);
        drop(connection);

        let ws = listen("127.0.0.1:0", ws).await;
        let db = Db::new(pool);
        let caddyfile = std::env::temp_dir().join(&name);
        let projects = std::env::temp_dir().join(format!("{name}_projects"));
        // Nothing to start, so nobody has Copilot.
        let engine = EngineConfig {
            program: ai.is_none().then(|| "/nowhere".into()),
            server: None,
            model: None,
            github_token: None,
            state_dir: ai.map_or_else(std::env::temp_dir, Path::to_owned),
        };
        let hosts = Hosts { resend: github.into(), token: format!("{github}/token"), gmail: github.into() };
        let texts = ["Doable <noreply@example.com>", "http://api.example", "http://localhost:3000"].map(str::to_owned);
        let previews = std::sync::Arc::new(rigo_api::preview::Previews::new(4000, next_ports()));
        let pglite = concat!(env!("CARGO_MANIFEST_DIR"), "/../../services/api/node_modules/@electric-sql/pglite");
        let app = App {
            db: db.clone(),
            tokens: Tokens::new(JWT_SECRET, "doable").unwrap(),
            project_tokens: Tokens::new(JWT_SECRET, "doable").unwrap(),
            internal_secret: INTERNAL_SECRET.into(),
            live: Live::new(&format!("http://{ws}"), INTERNAL_SECRET).unwrap(),
            actions: Actions::new(services(&projects.join("code")), true, "http://api.example".into()),
            spans: Spans::new(Level::Off, 0.0),
            cors: Cors::new("", false),
            limiter,
            calls: rigo_api::apps::limiter(),
            // As in `seed.sql`.
            vault: Vault::new("doable-dev-encryption-key".into(), Some(KEK), envelope).unwrap(),
            sandbox: rigo_api::sandbox::Sandbox::new(rigo_vault::Host::current()),
            production: false,
            projects: projects.clone(),
            made: projects.clone(),
            skills: projects.join(".skills"),
            program: env!("CARGO_BIN_EXE_rigo-api").into(),
            artifacts: projects.clone(),
            thumbnails: projects.clone(),
            sites: Sites {
                target: Some("test.cfargotunnel.com".into()),
                folder: projects.join("sites").to_str().unwrap().into(),
                prefix: "t-".into(),
                caddy: None,
                domain: "sites.example".into(),
                api_port: 4000,
                caddyfile: caddyfile.clone(),
                reload: vec!["test".into(), "-f".into(), caddyfile.to_str().unwrap().into()],
                lock: Mutex::default(),
                publishing: rigo_api::deploy::Publishing::new("", "http://app.test", "", "127.0.0.1:4000".into()),
                servers: Mutex::default(),
                logs: projects.join("servers"),
            },
            integrations: {
                let stand_in = Some(github.to_owned()).filter(|url| !url.is_empty());
                let returns = ["connect", "enhanced"].map(|name| format!("http://api.test/{name}"));
                Integrations::new(returns, None, None, stand_in).unwrap()
            },
            mcp: Mcp::new(true, "http://api.test/mcp".into()).unwrap(),
            notebooks: routes::Notebooks::new(github).unwrap(),
            cloudflare: {
                let texts = if github.is_empty() { [""; 4] } else { ["cf-token", "zone-1", "tunnel-1", "a.sites.example"] };
                Cloudflare::new(github, texts.map(str::to_owned)).unwrap()
            },
            chats: rigo_api::routes::Chats::new(0, 0),
            ai: Ai::new(github, Engines::new(engine), "doable-dev-encryption-key".into()).unwrap(),
            gemini: Gemini::start("http://127.0.0.1:9").await.unwrap(),
            turns: Turns::new(false, true),
            // Installed with `pnpm install`.
            databases: rigo_api::database::Databases::new(previews.clone(), projects.clone(), pglite.into()),
            previews,
            pictures: Default::default(),
            auth: {
                let one = |host: &str| format!("{github}{host}");
                let hosts = social::Hosts {
                    github: github.into(),
                    github_api: github.into(),
                    google: one("/google"),
                    google_token: one("/google/token"),
                    google_user: one("/google/user"),
                };
                let back = |path: &str| format!("http://localhost:4000{path}");
                let returns = social::Returns {
                    login: back("/oauth/github/login/callback"),
                    copilot: back("/oauth/github/copilot/callback"),
                    repository: back("/oauth/github/repo/callback"),
                    google: back("/auth/google/callback"),
                };
                let keys = Some(("id".to_owned(), "secret".to_owned()));
                let social = social::Social::new(hosts, returns, keys.clone(), keys).unwrap();
                // `with_envelopes` is also with limits.
                let mut auth = Auth::new(social, envelope.then(Limits::default));
                auth.install = Some(("install".into(), None));
                auth
            },
            // Any file will do, as nobody starts them.
            builtins: builtins("/bin/sh".into(), "/nowhere".into(), "http://127.0.0.1:9"),
            mail: Mail::new(hosts, None, Some(("google-id".into(), "google-secret".into())), texts, INTERNAL_SECRET).unwrap(),
            stripe,
        };
        let app = Arc::new(app);
        let api = listen("127.0.0.1:0", routes::router(app.clone())).await;
        Some(Self { client, url: format!("http://{api}"), db, app: Some(app), own: Some((server, name)), messages, caddyfile, projects })
    }

    pub fn recording(&self) -> bool {
        self.own.is_none()
    }

    pub fn address(&self) -> &str {
        self.url.trim_start_matches("http://")
    }

    /// Puts back the data the tests start with.
    pub async fn seed(&self) {
        self.db.pool().get().await.unwrap().batch_execute(include_str!("../seed.sql")).await.unwrap();
    }

    /// Starts a project's folder anew.
    pub fn write(&self, project: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let root = self.projects.join(project);
        let _ = std::fs::remove_dir_all(&root);
        for (name, content) in files {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        root
    }

    /// Gives a project what its server needs, with a stand-in for Vite.
    pub fn write_vite(&self, project: &str) -> PathBuf {
        let package = br#"{"name":"shop","dependencies":{}}"#;
        let vite: [(&str, &[u8]); 4] = [
            ("package.json", package), ("node_modules/vite/package.json", br#"{"type":"module"}"#),
            ("node_modules/.bin/vite", b""), ("node_modules/vite/bin/vite.js", include_bytes!("../vite.mjs")),
        ];
        self.write(project, &vite)
    }

    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client.request(method, format!("{}{path}", self.url))
    }

    pub async fn send(&self, method: Method, path: &str, user: &str, body: Value) -> (u16, Value) {
        let response = self.request(method, path).bearer_auth(token(user)).json(&body).send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or_default())
    }

    pub async fn stop(self) {
        if let Some(app) = &self.app {
            app.previews.stop_all().await;
            app.databases.stop_all().await;
            app.pictures.stop().await;
            app.actions.runner.stop().await;
        }
        self.db.pool().close();
        if self.own.is_some() {
            let _ = std::fs::remove_file(&self.caddyfile);
            let _ = std::fs::remove_dir_all(&self.projects);
        }
        if let Some((server, name)) = &self.own {
            let admin = db::pool(server, 1).unwrap().get().await.unwrap();
            admin.batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)")).await.unwrap();
        }
    }
}
