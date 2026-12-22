//! Signing up and in, which the recording cannot tell: tokens and codes are new
//! each time, and what must not work twice.

mod common;

use axum::{Json, Router, http::HeaderMap, routing::{get, post}};
use chrono::Utc;
use common::Service;
use reqwest::{Method, Response, Url};
use rigo_api::{params, totp};
use serde_json::{Value, json};

impl Service {
    /// Without being signed in.
    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let response = self.request(Method::POST, path).json(&body).send().await.unwrap();
        (response.status().as_u16(), response.json().await.unwrap_or_default())
    }

    async fn row(&self, query: &'static str, value: &str) -> Value {
        self.db.one(query, params![value]).await.unwrap().unwrap_or_default()
    }

    async fn who(&self, token: &str) -> Value {
        let response = self.request(Method::GET, "/auth/me").bearer_auth(token).send().await.unwrap();
        response.json::<Value>().await.unwrap()["user"].take()
    }
}

fn person(name: &str) -> Value {
    json!({ "email": format!("{name}@example.com"), "password": "Rahasia123", "displayName": name })
}

#[tokio::test]
async fn the_first_one_owns_the_platform() {
    let Some(service) = Service::start().await else { return };
    let vault = &service.app.as_ref().unwrap().vault;
    const SETTINGS: &str = "
        INSERT INTO platform_config (key, value) VALUES ('setup.ai_provider_key', to_jsonb($1::text)), ('setup.ai_provider', '\"anthropic\"')
        ON CONFLICT (key) DO UPDATE SET value = excluded.value";
    service.db.all(SETTINGS, params![vault.seal("sk-setup").unwrap()]).await.unwrap();
    const DEFAULTS: &str = "
        INSERT INTO platform_ai_defaults (plan, source, provider_model) VALUES ('free', 'custom', 'some-model')
        ON CONFLICT (plan) DO UPDATE SET source = 'custom', provider_model = 'some-model', provider_id = NULL";
    service.db.all(DEFAULTS, &[]).await.unwrap();

    let (status, first) = service.post("/auth/register", person("Satu")).await;
    assert_eq!((status, &first["user"]["isPlatformAdmin"], &first["user"]["platformRole"]), (201, &json!(true), &json!("owner")), "{first}");
    let (status, second) = service.post("/auth/register", person("dua dua")).await;
    assert_eq!((status, &second["user"]["isPlatformAdmin"]), (400, &Value::Null), "a space is no part of an address");
    let mut other = person("dua");
    other["displayName"] = "Satu".into();
    other["bootstrap_token"] = "install".into();
    let (status, second) = service.post("/auth/register", other).await;
    assert_eq!((status, &second["user"]["isPlatformAdmin"]), (201, &json!(false)), "{second}");

    const OF: &str = "
        SELECT workspace.name, slug, plan, balance.daily_credits, member.role, ai.default_source, ai.default_provider_model,
          ai.suggestion_provider_id = ai.default_provider_id AS same, provider.workspace_id = workspace.id AS own,
          pgp_sym_decrypt(provider.encrypted_api_key::bytea, 'doable-dev-encryption-key') AS key, provider_type, show_model_selector,
          (SELECT count(*)::int4 FROM mcp_connectors c WHERE c.workspace_id = workspace.id AND status = 'active') AS connectors
        FROM users JOIN workspaces workspace ON owner_id = users.id
        JOIN credit_balances balance ON balance.workspace_id = workspace.id AND balance.user_id = users.id
        JOIN workspace_members member ON member.workspace_id = workspace.id
        JOIN workspace_ai_settings ai ON ai.workspace_id = workspace.id
        JOIN ai_providers provider ON provider.id = default_provider_id WHERE email = $1";
    let mut right = json!({
        "name": "Satu's workspace", "slug": "satu", "plan": "enterprise", "daily_credits": i32::MAX, "role": "owner",
        "default_source": "custom", "default_provider_model": "some-model", "same": true, "own": true, "key": "sk-setup",
        "provider_type": "anthropic", "show_model_selector": false, "connectors": 4,
    });
    assert_eq!(service.row(OF, "satu@example.com").await, right);
    let mut found = service.row(OF, "dua@example.com").await;
    let slug = found["slug"].take();
    assert!(slug.as_str().unwrap().starts_with("satu-"), "{slug}");
    assert!(found["daily_credits"].take().as_i64().unwrap() < 1000);
    (right["slug"], right["plan"], right["daily_credits"]) = (Value::Null, "free".into(), Value::Null);
    assert_eq!(found, right);

    // Someone who comes back gets no second workspace, not even twice at once.
    let token = second["tokens"]["accessToken"].as_str().unwrap();
    service.db.all("DELETE FROM workspaces WHERE slug = $1", params![slug.as_str()]).await.unwrap();
    tokio::join!(service.who(token), service.who(token), service.who(token), service.who(token));
    const COUNT: &str = "SELECT count(*)::int4 AS count FROM workspaces JOIN users ON users.id = owner_id WHERE email = $1";
    assert_eq!(service.row(COUNT, "dua@example.com").await["count"], 1);
    const AUDIT: &str = "SELECT details FROM admin_audit_log WHERE action = $1";
    assert_eq!(service.row(AUDIT, "bootstrap_promote_owner").await["details"]["reason"], "first_user");
    const LETTERS: &str = "SELECT count(*)::int4 AS count FROM email_queue WHERE template = $1";
    assert_eq!(service.row(LETTERS, "welcome").await["count"], 2);
    service.stop().await;
}

#[tokio::test]
async fn the_installation_token_works_until_it_ends() {
    let Some(service) = Service::start().await else { return };
    service.seed().await;
    let register = async |name: &str, token: &str| {
        let mut body = person(name);
        body["bootstrap_token"] = token.into();
        service.post("/auth/register", body).await.1["user"]["isPlatformAdmin"].take()
    };
    const END: &str = "
        INSERT INTO platform_config (key, value) VALUES ('bootstrap_token_expires_at', to_jsonb($1::text))
        ON CONFLICT (key) DO UPDATE SET value = excluded.value";
    assert_eq!(register("a1", "install").await, false, "it has no end");
    service.db.all(END, params!["2020-01-01T00:00:00Z"]).await.unwrap();
    assert_eq!(register("a2", "install").await, false, "it ended");
    service.db.all(END, params!["2099-01-01T00:00:00Z"]).await.unwrap();
    assert_eq!(register("a3", "guess").await, false);
    assert_eq!(register("a4", "install").await, true);
    assert_eq!(register("a5", "install").await, false, "it works once");
    service.stop().await;
}

#[tokio::test]
async fn sessions_and_passwords() {
    let Some(service) = Service::start().await else { return };
    service.seed().await;
    let ani = |password: &str| json!({ "email": "ani2@example.com", "password": password });
    let (_, session) = service.post("/auth/register", ani("Rahasia123")).await;
    let refresh = json!({ "refreshToken": session["tokens"]["refreshToken"] });
    let at_once = tokio::join!(service.post("/auth/refresh", refresh.clone()), service.post("/auth/refresh", refresh.clone()));
    let mut statuses = [at_once.0.0, at_once.1.0];
    statuses.sort();
    assert_eq!(statuses, [200, 401], "a refresh token works once");
    let renewed = if at_once.0.0 == 200 { at_once.0.1 } else { at_once.1.1 };
    assert_eq!(service.who(renewed["tokens"]["accessToken"].as_str().unwrap()).await["email"], "ani2@example.com");
    let access = json!({ "refreshToken": renewed["tokens"]["accessToken"] });
    assert_eq!(service.post("/auth/refresh", access).await.0, 401);

    // Out of two links, one is used, and once.
    service.db.all("TRUNCATE email_queue", &[]).await.unwrap();
    for _ in 0..2 {
        service.post("/auth/forgot-password", json!({ "email": "ANI2@example.com" })).await;
    }
    let letters = service.db.all("SELECT html, template_data FROM email_queue ORDER BY created_at", &[]).await.unwrap();
    let link = |letter: &Value| {
        let html = letter["html"].as_str().unwrap();
        html.split("http://localhost:3000/reset-password?token=").nth(1).unwrap()[..64].to_owned()
    };
    assert!(!letters[0]["template_data"].to_string().contains(&link(&letters[0])));
    let reset = async |token: &str, password: &str| {
        service.post("/auth/reset-password", json!({ "token": token, "password": password })).await.0
    };
    let token = link(&letters[0]);
    let twice = tokio::join!(reset(&token, "Baru12345"), reset(&token, "Baru12345"));
    assert_eq!(twice.0 + twice.1, 600);
    assert_eq!((reset(&token, "Lagi12345").await, reset(&link(&letters[1]), "Lagi12345").await), (400, 400));
    assert_eq!(service.post("/auth/login", ani("Rahasia123")).await.0, 401);
    let old = json!({ "refreshToken": renewed["tokens"]["refreshToken"] });
    assert_eq!(service.post("/auth/refresh", old).await.0, 401, "whoever had the old password is signed out");
    let (status, session) = service.post("/auth/login", ani("Baru12345")).await;
    assert_eq!(status, 200);

    // Someone who may not come in any more does not stay in either.
    service.db.all("UPDATE users SET approval_status = 'rejected' WHERE email = 'ani2@example.com'", &[]).await.unwrap();
    let refresh = json!({ "refreshToken": session["tokens"]["refreshToken"] });
    assert_eq!(service.post("/auth/refresh", refresh).await.0, 401);
    assert_eq!(service.post("/auth/login", ani("Baru12345")).await.1["error"], "ACCOUNT_DENIED");
    service.stop().await;
}

#[tokio::test]
async fn codes_work_once() {
    let Some(service) = Service::start().await else { return };
    service.seed().await;
    let me = json!({ "email": "ani3@example.com", "password": "Rahasia123" });
    let (_, session) = service.post("/auth/register", me.clone()).await;
    let token = session["tokens"]["accessToken"].as_str().unwrap().to_owned();
    let send = async |path: &str, body: Value| {
        let request = service.request(Method::POST, path).bearer_auth(&token).json(&body);
        let response = request.send().await.unwrap();
        (response.status().as_u16(), response.json::<Value>().await.unwrap())
    };
    let (_, started) = send("/auth/mfa/enroll/start", json!({})).await;
    let secret = started["secret"].as_str().unwrap().to_owned();
    assert!(started["otpauthUrl"].as_str().unwrap().contains(&secret));
    assert!(!service.db.all("SELECT secret_ciphertext FROM user_mfa_factors", &[]).await.unwrap().iter().any(|row| row.to_string().contains(&secret)));
    let code = || totp::code_at(&secret, Utc::now().timestamp()).unwrap();
    assert_eq!(service.post("/auth/login", me.clone()).await.1["mfaRequired"], Value::Null, "it is not on yet");
    let (status, on) = send("/auth/mfa/enroll/verify", json!({ "code": code() })).await;
    assert_eq!((status, on["recoveryCodes"].as_array().unwrap().len()), (200, 10));
    assert_eq!(send("/auth/mfa/enroll/start", json!({})).await.0, 409);

    let (_, asked) = service.post("/auth/login", me.clone()).await;
    assert_eq!((&asked["mfaRequired"], &asked["tokens"]), (&json!(true), &Value::Null));
    assert_eq!(service.who(asked["mfaToken"].as_str().unwrap()).await, Value::Null);
    let verify = async |code: &str| {
        service.post("/auth/mfa/verify", json!({ "mfaToken": asked["mfaToken"], "code": code })).await
    };
    // Not at the end of a half minute, so both use the same one.
    while Utc::now().timestamp() % totp::STEP > 25 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let same = code();
    let (one, two) = tokio::join!(verify(&same), verify(&same));
    let mut statuses = [one.0, two.0];
    statuses.sort();
    assert_eq!(statuses, [200, 401]);
    let kept = on["recoveryCodes"][3].as_str().unwrap().to_uppercase().replace('-', " ");
    let (one, two) = tokio::join!(verify(&kept), verify(&kept));
    let (good, bad) = if one.0 == 200 { (one, two) } else { (two, one) };
    assert_eq!((good.0, bad.0, &good.1["usedRecovery"], &good.1["unusedRecoveryCodes"]), (200, 401, &json!(true), &json!(9)));
    let refresh = json!({ "refreshToken": good.1["tokens"]["refreshToken"] });

    let sure = |code: &Value| json!({ "password": "Rahasia123", "code": code });
    let (_, renewed) = send("/auth/mfa/recovery-codes/regenerate", sure(&on["recoveryCodes"][0])).await;
    assert_eq!(send("/auth/mfa/disable", sure(&on["recoveryCodes"][1])).await.0, 401, "those are gone");
    assert_eq!(send("/auth/mfa/disable", sure(&renewed["recoveryCodes"][1])).await, (200, json!({ "enabled": false })));
    assert_eq!(service.post("/auth/refresh", refresh).await.0, 401);
    assert_eq!(service.post("/auth/login", me).await.1["mfaRequired"], Value::Null);
    service.stop().await;
}

#[tokio::test]
async fn guessing_is_limited() {
    let Some(service) = Service::with_envelopes().await else { return };
    service.seed().await;
    let login = async |address: &str, password: &str| {
        let body = json!({ "email": "ani@example.com", "password": password });
        let request = service.request(Method::POST, "/auth/login").header("x-real-ip", address).json(&body);
        request.send().await.unwrap()
    };
    for _ in 0..10 {
        assert_eq!(login("1.1.1.1", "guess").await.status(), 401);
    }
    let refused = login("1.1.1.1", "Rahasia123").await;
    assert_eq!((refused.status().as_u16(), refused.headers().contains_key("retry-after")), (429, true));
    assert_eq!(login("1.1.1.2", "Rahasia123").await.status(), 200);

    // Codes are counted for the account, wherever they come from.
    let body = json!({ "email": "budi@example.com", "password": "Rahasia123" });
    let request = service.request(Method::POST, "/auth/login").header("x-real-ip", "2.0.0.0").json(&body);
    let asked: Value = request.send().await.unwrap().json().await.unwrap();
    let mut statuses = Vec::new();
    for n in 1..=11 {
        let body = json!({ "mfaToken": asked["mfaToken"], "code": "zzzzz-zzzzz" });
        let request = service.request(Method::POST, "/auth/mfa/verify").header("x-real-ip", format!("2.0.0.{n}")).json(&body);
        statuses.push(request.send().await.unwrap().status().as_u16());
    }
    assert_eq!((statuses[9], statuses[10]), (401, 429));
    service.stop().await;
}

/// GitHub and Google. Whatever is given as the code comes back as the token, and
/// says who it is.
async fn services() -> String {
    let who = |headers: &HeaderMap| headers["authorization"].to_str().unwrap().trim_start_matches("Bearer ").to_owned();
    let router = Router::new()
        .route("/login/oauth/access_token", post(|Json(body): Json<Value>| async move {
            assert_eq!((&body["client_id"], &body["client_secret"]), (&json!("id"), &json!("secret")));
            Json(if body["code"] == "bad" { json!({ "error": "bad_verification_code" }) } else { json!({ "access_token": body["code"] }) })
        }))
        .route("/user", get(move |headers: HeaderMap| async move {
            let who = who(&headers);
            let id = who.bytes().fold(7, |id, byte| id * 31 % 1_000_003 + i64::from(byte));
            Json(json!({ "id": id, "login": who, "name": format!("<b>{who}</b>"), "email": "budi@example.com", "avatar_url": "https://x.example/a" }))
        }))
        .route("/user/emails", get(move |headers: HeaderMap| async move {
            let who = who(&headers);
            Json(json!([
                { "email": "other@example.com", "verified": false, "primary": false },
                { "email": format!("{who}@example.com"), "verified": who != "liar", "primary": true },
            ]))
        }))
        .route("/google/token", post(|body: String| async move {
            let code = body.split('&').find_map(|part| part.strip_prefix("code=")).unwrap().to_owned();
            Json(json!({ "access_token": code }))
        }))
        .route("/google/user", get(move |headers: HeaderMap| async move {
            let who = who(&headers);
            Json(json!({ "sub": format!("g-{who}"), "name": who, "email": format!("{who}@example.com"), "email_verified": who != "liar" }))
        }));
    format!("http://{}", common::listen("127.0.0.1:0", router).await)
}

fn location(response: &Response) -> Url {
    response.headers()["location"].to_str().unwrap().parse().unwrap()
}

fn value(url: &Url, name: &str) -> Option<String> {
    url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned())
}

/// What is after the `#`.
fn hidden(mut url: Url) -> Url {
    let hidden = url.fragment().map(str::to_owned);
    url.set_query(hidden.as_deref());
    url
}

#[tokio::test]
async fn signing_in_with_others() {
    let stub = services().await;
    let Some(service) = Service::with_github(&stub).await else { return };
    service.seed().await;
    let start = async |path: &str| {
        let response = service.request(Method::GET, path).send().await.unwrap();
        let cookie = response.headers()["set-cookie"].to_str().unwrap().to_owned();
        assert!(cookie.contains("HttpOnly; SameSite=Lax"), "{cookie}");
        (value(&location(&response), "state").unwrap(), cookie.split(';').next().unwrap().to_owned())
    };
    let back = async |path: &str, code: &str, state: &str, cookie: &str| {
        let query = [("code", code), ("state", state)];
        let request = service.request(Method::GET, path).query(&query).header("cookie", format!("a=b; {cookie}"));
        location(&request.send().await.unwrap())
    };
    const GITHUB: &str = "/oauth/github/login/callback";
    const GOOGLE: &str = "/auth/google/callback";

    let (state, cookie) = start("/auth/github?returnTo=/editor/1").await;
    let home = back(GITHUB, "dodi", &state, &cookie).await;
    assert_eq!((home.path(), home.query()), ("/auth/callback", None));
    let home = hidden(home);
    assert_eq!(value(&home, "returnTo").as_deref(), Some("/editor/1"));
    let user = service.who(&value(&home, "accessToken").unwrap()).await;
    assert_eq!((&user["id"], &user["displayName"]), (&json!("00000000-0000-4000-8000-00000000000d"), &json!("")));

    // A link made by someone else does not sign anyone in.
    let (_, other) = start("/auth/github").await;
    for (path, state, cookie) in [(GITHUB, &*state, &*other), (GITHUB, &state, ""), (GITHUB, "x", &cookie), (GOOGLE, &state, &cookie)] {
        assert_eq!(value(&back(path, "ani", state, cookie).await, "error").as_deref(), Some("invalid_state"));
    }
    let (state, cookie) = start("/auth/github?returnTo=//evil.example").await;
    assert_eq!(value(&hidden(back(GITHUB, "dodi", &state, &cookie).await), "returnTo"), None);
    // An address counts when the service checked it.
    assert_eq!(value(&back(GITHUB, "liar", &state, &cookie).await, "error").as_deref(), Some("no_email"));
    assert_eq!(value(&back(GITHUB, "bad", &state, &cookie).await, "error").as_deref(), Some("oauth_failed"));
    // The second step is not skipped.
    let budi = hidden(back(GITHUB, "budi", &state, &cookie).await);
    assert!(value(&budi, "mfaToken").is_some() && value(&budi, "accessToken").is_none());
    let new = hidden(back(GITHUB, "baru", &state, &cookie).await);
    let user = service.who(&value(&new, "accessToken").unwrap()).await;
    assert_eq!((&user["displayName"], &user["isPlatformAdmin"]), (&json!("baru"), &json!(false)));

    let (state, cookie) = start("/auth/google").await;
    assert_eq!(value(&back(GOOGLE, "liar", &state, &cookie).await, "error").as_deref(), Some("no_email"));
    let same = hidden(back(GOOGLE, "baru", &state, &cookie).await);
    assert_eq!(service.who(&value(&same, "accessToken").unwrap()).await["id"], user["id"]);
    service.send(Method::PUT, "/admin/signups/config", "dodi", json!({ "enabled": true })).await;
    let waits = back(GOOGLE, "nanti", &state, &cookie).await;
    assert_eq!((waits.path(), value(&waits, "pending").as_deref()), ("/login", Some("1")));

    // Copilot.
    let (state, cookie) = start("/auth/github/copilot?workspaceId=10000000-0000-4000-8000-000000000001&scope=workspace").await;
    let page = back("/oauth/github/copilot/callback", "octo", &state, &cookie).await;
    assert_eq!((page.path(), page.query()), ("/ai-settings/callback", None));
    assert_eq!(value(&hidden(page), "githubToken").as_deref(), Some("octo"));

    // Repositories: only for who asked.
    let ask = json!({ "returnTo": "/editor/2" });
    let (_, asked) = service.send(Method::POST, "/github/connect", "ani", ask).await;
    let state = value(&asked["data"]["url"].as_str().unwrap().parse().unwrap(), "state").unwrap();
    let page = hidden(back("/oauth/github/repo/callback", "octo", &state, "").await);
    assert_eq!((page.path(), value(&page, "state").as_deref()), ("/connect/github", Some(&*state)));
    let finish = json!({ "code": "octo", "state": state });
    assert_eq!(service.send(Method::POST, "/github/connect/finish", "budi", finish.clone()).await.0, 400);
    let done = json!({ "data": { "returnTo": "/editor/2", "githubUsername": "octo" } });
    assert_eq!(service.send(Method::POST, "/github/connect/finish", "ani", finish).await, (200, done));
    const TOKEN: &str = "
        SELECT pgp_sym_decrypt(access_token_encrypted::bytea, 'doable-dev-encryption-key') AS token FROM github_user_tokens
        WHERE user_id = $1";
    assert_eq!(service.row(TOKEN, "00000000-0000-4000-8000-00000000000a").await["token"], "octo");
    let away = json!({ "returnTo": "https://evil.example" });
    assert_eq!(service.send(Method::POST, "/github/connect", "ani", away).await.0, 400);
    service.stop().await;
}
