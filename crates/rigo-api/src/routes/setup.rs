//! What whoever runs the platform sets up first. Secrets are saved encrypted, and
//! are never shown again.

use std::{collections::HashMap, env::{split_paths, var_os}, sync::LazyLock};

use axum::extract::{Path, State};
use chrono::Utc;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{admin_projects::{error_of, system}, ai_settings::save_defaults, signups};
use crate::{
    Shared,
    audit::{Client, Target, record},
    db::{iso, json as as_json},
    http::{Answer, Failure, Json, PlatformAdmin, answer, data, fail, refuse},
    params,
    providers::Service,
    zod::{Rule, Schema, object, one_of, text, uuid},
};

static AI: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("provider", one_of(&["anthropic", "openai", "copilot", "custom", "github_copilot", "byok"])),
        ("apiKey", text().min(1).optional()),
        ("baseUrl", text().rule(Rule::Url).optional()),
        ("model", text().min(1).max(120).optional()),
        ("setAsPlanDefault", Schema::Bool.default(true)),
        ("copilotAccountId", uuid().optional()),
        ("copilotModel", text().min(1).max(120).optional()),
    ])
});

static EMBEDDING: LazyLock<Schema> = LazyLock::new(|| {
    object([
        // All of them speak like OpenAI.
        ("provider", one_of(&["openai", "gemini", "custom"])),
        ("apiKey", text().min(1)),
        ("baseUrl", text().rule(Rule::Url)),
        ("model", text().min(1).max(120)),
        ("bindToAdminWorkspace", Schema::Bool.default(true)),
    ])
});

static LOGIN: LazyLock<Schema> =
    LazyLock::new(|| object([("clientId", text().min(1)), ("clientSecret", text().min(1))]));

static SUPABASE: LazyLock<Schema> =
    LazyLock::new(|| object([("url", text().rule(Rule::Url)), ("serviceRoleKey", text().min(1))]));

static NAME: LazyLock<Schema> = LazyLock::new(|| object([("name", text().trim().min(1).max(80))]));

static BILLING: LazyLock<Schema> = LazyLock::new(|| {
    let names = ["stripeSecretKey", "stripeWebhookSecret", "stripeProMonthlyPriceId", "stripeBusinessMonthlyPriceId"];
    object(names.map(|name| (name, text().min(1).optional())))
});

static POLICY: LazyLock<Schema> = LazyLock::new(|| object([("requireApproval", Schema::Bool)]));

static CLOUDFLARE: LazyLock<Schema> = LazyLock::new(|| object([("action", one_of(&["skip", "use_tunnel"]))]));

/// Saves settings, without those that are null. The second ones are secret.
async fn save(app: &Shared, user: Uuid, plain: &[(&str, &Value)], secret: &[(&str, &Value)]) -> Result<(), Failure> {
    let mut settings = Map::new();
    for (name, value) in plain.iter().filter(|(_, value)| !value.is_null()) {
        settings.insert((*name).to_owned(), (*value).clone());
    }
    for (name, value) in secret {
        if let Some(text) = value.as_str() {
            settings.insert((*name).to_owned(), app.vault.seal(text)?.into());
        }
    }
    const QUERY: &str = "
        INSERT INTO platform_config (key, value, updated_by, updated_at)
        SELECT key, value, $2::uuid, now() FROM jsonb_each($1::jsonb)
        ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_by = EXCLUDED.updated_by, updated_at = now()";
    app.db.all(QUERY, params![as_json(&settings.into()), user]).await?;
    Ok(())
}

/// The first workspace that an admin runs.
async fn own_workspace(app: &Shared, user: Uuid) -> Result<Option<String>, Failure> {
    const QUERY: &str = "
        SELECT w.id FROM workspaces w JOIN workspace_members m ON m.workspace_id = w.id
        WHERE m.user_id = $1 AND m.role IN ('owner', 'admin') ORDER BY w.created_at, w.id LIMIT 1";
    let found = app.db.one(QUERY, params![user]).await?;
    Ok(found.and_then(|workspace| workspace["id"].as_str().map(str::to_owned)))
}

struct Provider<'a> {
    label: String,
    kind: &'a str,
    url: &'a str,
    key: &'a str,
    /// For embeddings, and not for chats.
    embedding: bool,
}

/// Adds a provider to a workspace, or changes the one from before. Returns its id.
async fn keep(app: &Shared, workspace: &str, user: Uuid, provider: &Provider<'_>) -> Result<Value, Failure> {
    const QUERY: &str = "
        WITH known AS (
          SELECT id FROM ai_providers WHERE workspace_id = $1 AND scope = 'workspace'
            AND CASE WHEN $7 THEN role = 'embedding' ELSE role <> 'embedding' AND label = $3 END
          ORDER BY updated_at DESC LIMIT 1
        ),
        updated AS (
          UPDATE ai_providers SET label = $3, provider_type = $4, base_url = $5, is_valid = true,
            encrypted_api_key = pgp_sym_encrypt($6, $8)::text, updated_at = now()
          WHERE id IN (SELECT id FROM known) RETURNING id
        ),
        added AS (
          INSERT INTO ai_providers
            (workspace_id, added_by, label, provider_type, base_url, encrypted_api_key, role)
          SELECT $1, $2, $3, $4, $5, pgp_sym_encrypt($6, $8)::text, CASE WHEN $7 THEN 'embedding' ELSE 'chat' END
          WHERE NOT EXISTS (SELECT FROM known) RETURNING id
        )
        SELECT id FROM updated UNION ALL SELECT id FROM added";
    let Provider { label, kind, url, key, embedding } = provider;
    let values = params![workspace, user, label, *kind, *url, *key, *embedding, &app.ai.passphrase];
    Ok(app.db.one(QUERY, values).await?.unwrap_or_default()["id"].clone())
}

/// Makes an account or a provider the choice of a workspace, and of all plans.
async fn choose(
    app: &Shared,
    workspace: &str,
    user: Uuid,
    (account, provider): (&Value, &Value),
    model: &Value,
    plans: bool,
) -> Result<(), Failure> {
    let copilot = !account.is_null();
    let of = |wanted: bool| if wanted { model.clone() } else { Value::Null };
    let mut choice = Map::new();
    for prefix in ["default", "suggestion"] {
        for (name, value) in [
            ("source", if copilot { "copilot" } else { "custom" }.into()),
            ("copilot_account_id", account.clone()),
            ("copilot_model", of(copilot)),
            ("provider_id", provider.clone()),
            ("provider_model", of(!copilot)),
        ] {
            choice.insert(format!("{prefix}_{name}"), value);
        }
    }
    let kept = json!(choice);
    save_defaults(app, workspace, user, choice).await?;
    if !plans {
        return Ok(());
    }
    const QUERY: &str = "
        INSERT INTO platform_ai_defaults
          (plan, source, copilot_account_id, copilot_model, provider_id, provider_model, updated_by)
        SELECT plan, $1, $2, $3, $4, $5, $6 FROM unnest('{free,pro,business,enterprise}'::text[]) plan
        ON CONFLICT (plan) DO UPDATE SET source = EXCLUDED.source, copilot_account_id = EXCLUDED.copilot_account_id,
          copilot_model = EXCLUDED.copilot_model, provider_id = EXCLUDED.provider_id,
          provider_model = EXCLUDED.provider_model, updated_by = EXCLUDED.updated_by, updated_at = now()";
    let text = |name: &str| kept[format!("default_{name}")].as_str();
    let values = params![
        text("source"), text("copilot_account_id"), text("copilot_model"), text("provider_id"),
        text("provider_model"), user,
    ];
    app.db.all(QUERY, values).await?;
    Ok(())
}

pub async fn ai(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    body: Json,
) -> Answer {
    let body = body.fields(&AI)?;
    let text = |name: &str| body[name].as_str();
    let provider = match text("provider").unwrap_or_default() {
        "github_copilot" => "copilot",
        "byok" => "custom",
        other => other,
    };
    let kind = if provider == "anthropic" { "anthropic" } else { "openai" };
    let usual = if provider == "anthropic" { "https://api.anthropic.com" } else { "https://api.openai.com/v1" };
    let url = text("baseUrl").unwrap_or(usual);
    let key = text("apiKey").filter(|_| provider != "copilot");
    if key.is_some() {
        let service = Service { kind, url, key, bearer: None, version: None, preset: None };
        let check = app.ai.check(&service).await;
        if !check.ok {
            return fail(422, check.error.as_deref().unwrap_or("Provider validation failed"));
        }
    }
    let name = Value::from(provider);
    let plain = [
        ("setup.ai_provider", &name), ("setup.ai_provider_base_url", &body["baseUrl"]), ("setup.ai_model", &body["model"]),
    ];
    save(&app, me, &plain, &[("setup.ai_provider_key", &body["apiKey"])]).await?;

    let plans = body["setAsPlanDefault"] == true;
    let failed = |failure: Failure, code: &str| match failure {
        Failure::Internal(reason) => {
            tracing::error!("cannot use what was set up: {reason}");
            let body = json!({ "ok": false, "error": code, "detail": "It could not be saved" });
            refuse::<()>(500, body)
        }
        failure => Err(failure),
    };
    if let Some(key) = key {
        let work = async {
            let Some(workspace) = own_workspace(&app, me).await? else { return Ok(()) };
            let label = text("model").map_or_else(|| provider.to_owned(), |model| format!("{provider} {model}"));
            let new = Provider { label, kind, url, key, embedding: false };
            let id = keep(&app, &workspace, me, &new).await?;
            choose(&app, &workspace, me, (&Value::Null, &id), &body["model"], plans).await
        };
        work.await.or_else(|failure| failed(failure, "PLAN_DEFAULTS_INSERT_FAILED"))?;
    }
    if provider == "copilot" && body["copilotAccountId"].is_string() && body["copilotModel"].is_string() {
        let work = async {
            // It was connected to one of the workspaces that they run.
            const QUERY: &str = "
                SELECT account.workspace_id FROM github_copilot_accounts account
                JOIN workspace_members m ON m.workspace_id = account.workspace_id AND m.user_id = $2
                WHERE account.id = $1 AND account.scope = 'workspace' AND m.role IN ('owner', 'admin')";
            let found = app.db.one(QUERY, params![text("copilotAccountId"), me]).await?;
            let Some(workspace) = found.as_ref().and_then(|found| found["workspace_id"].as_str()) else {
                let detail = "No such account in a workspace of yours";
                return refuse(400, json!({ "ok": false, "error": "COPILOT_BINDING_FAILED", "detail": detail }));
            };
            let choice = (&body["copilotAccountId"], &Value::Null);
            choose(&app, workspace, me, choice, &body["copilotModel"], plans).await
        };
        work.await.or_else(|failure| failed(failure, "COPILOT_BINDING_FAILED"))?;
    }
    let details = json!({ "provider": provider, "model": body["model"], "copilotModel": body["copilotModel"] });
    record(&app, me, &client, "setup_save_ai_provider", Target::Everything, &details).await;
    answer(200, json!({ "ok": true }))
}

/// The provider of embeddings for workspaces without one of their own.
async fn save_embedding(app: &Shared, me: Uuid, client: &Client, body: &Value, action: &str) -> Answer {
    let text = |name: &str| body[name].as_str().unwrap_or_default();
    let (url, key, model) = (text("baseUrl"), text("apiKey"), text("model"));
    let size = match app.ai.embedding_size(url, key, model).await {
        Ok(size) => size,
        Err(error) => {
            return refuse(422, json!({ "ok": false, "error": "EMBEDDING_PROBE_FAILED", "detail": error }));
        }
    };
    let kind = Value::from("openai");
    let plain = [
        ("setup.embedding_provider", &kind), ("setup.embedding_base_url", &body["baseUrl"]),
        ("setup.embedding_model", &body["model"]),
    ];
    save(app, me, &plain, &[("setup.embedding_api_key", &body["apiKey"])]).await?;

    // The own projects of the admin use it too, and can change it.
    let mut id = Value::Null;
    if body["bindToAdminWorkspace"] != false
        && let Some(workspace) = own_workspace(app, me).await?
    {
        let label = format!("openai embeddings ({model})");
        id = keep(app, &workspace, me, &Provider { label, kind: "openai", url, key, embedding: true }).await?;
        const QUERY: &str = "
            INSERT INTO workspace_ai_settings
              (workspace_id, default_embedding_provider_id, default_embedding_model, updated_by)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (workspace_id) DO UPDATE SET
              default_embedding_provider_id = EXCLUDED.default_embedding_provider_id,
              default_embedding_model = EXCLUDED.default_embedding_model, updated_by = EXCLUDED.updated_by";
        app.db.all(QUERY, params![workspace, id.as_str(), model, me]).await?;
    }
    let details = json!({ "provider": kind, "model": model, "baseUrl": url, "dims": size });
    record(app, me, client, action, Target::Everything, &details).await;
    answer(200, json!({ "ok": true, "providerId": id, "dimensions": size }))
}

pub async fn embedding(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    body: Json,
) -> Answer {
    save_embedding(&app, me, &client, &body.fields(&EMBEDDING)?, "setup_save_ai_embedding_provider").await
}

pub async fn set_embedding(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    body: Json,
) -> Answer {
    let mut body = body.fields(&EMBEDDING)?;
    body["bindToAdminWorkspace"] = true.into();
    save_embedding(&app, me, &client, &body, "admin_update_embedding_provider").await
}

pub async fn read_embedding(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let settings = Settings::read(&app).await?;
    let get = |name: &str| settings.get(name);
    data(json!({
        "provider": get("setup.embedding_provider"), "baseUrl": get("setup.embedding_base_url"),
        "model": get("setup.embedding_model"),
        "configured": settings.has("setup.embedding_provider") && settings.has("setup.embedding_api_key"),
        "apiKeyMasked": settings.hidden("setup.embedding_api_key"),
    }))
}

/// For signing in with another service, or for connecting to it.
pub async fn login(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(service): Path<String>,
    client: Client,
    body: Json,
) -> Answer {
    let (prefix, action) = match service.as_str() {
        "google" => ("setup.google", "setup_save_google_oauth"),
        "github" => ("setup.github", "setup_save_github_oauth"),
        "supabase" => ("setup.supabase_oauth", "setup_save_supabase_oauth"),
        _ => return fail(404, "Not found"),
    };
    let body = body.fields(&LOGIN)?;
    let (id, secret) = (format!("{prefix}_client_id"), format!("{prefix}_client_secret"));
    save(&app, me, &[(&id, &body["clientId"])], &[(&secret, &body["clientSecret"])]).await?;
    if service == "supabase" {
        // Where the integrations look for it.
        const QUERY: &str = "
            WITH old AS (
              UPDATE oauth_apps SET client_id = $1, client_secret_encrypted = pgp_sym_encrypt($2, $3),
                credentials_format = 'pgp_sym', is_global = true
              WHERE integration_id = 'supabase-mgmt' AND workspace_id IS NULL RETURNING id
            )
            INSERT INTO oauth_apps (integration_id, client_id, client_secret_encrypted, credentials_format, is_global)
            SELECT 'supabase-mgmt', $1, pgp_sym_encrypt($2, $3), 'pgp_sym', true WHERE NOT EXISTS (SELECT FROM old)";
        let values = params![body["clientId"].as_str(), body["clientSecret"].as_str(), &app.ai.passphrase];
        app.db.all(QUERY, values).await?;
    }
    record(&app, me, &client, action, Target::Everything, &json!({ "clientId": body["clientId"] })).await;
    answer(200, json!({ "ok": true }))
}

pub async fn supabase(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    body: Json,
) -> Answer {
    let body = body.fields(&SUPABASE)?;
    let secret = [("setup.supabase_service_role_key", &body["serviceRoleKey"])];
    save(&app, me, &[("setup.supabase_url", &body["url"])], &secret).await?;
    record(&app, me, &client, "setup_save_supabase", Target::Everything, &json!({ "url": body["url"] })).await;
    answer(200, json!({ "ok": true }))
}

pub async fn name(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, client: Client, body: Json) -> Answer {
    let body = body.fields(&NAME)?;
    save(&app, me, &[("setup.workspace_name", &body["name"])], &[]).await?;
    record(&app, me, &client, "setup_save_workspace_name", Target::Everything, &body).await;
    answer(200, json!({ "ok": true, "name": body["name"] }))
}

pub async fn billing(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    body: Json,
) -> Answer {
    let body = body.fields(&BILLING)?;
    let plain = [
        ("setup.stripe_pro_monthly_price_id", &body["stripeProMonthlyPriceId"]),
        ("setup.stripe_business_monthly_price_id", &body["stripeBusinessMonthlyPriceId"]),
    ];
    let secret = [
        ("setup.stripe_secret_key", &body["stripeSecretKey"]),
        ("setup.stripe_webhook_secret", &body["stripeWebhookSecret"]),
    ];
    save(&app, me, &plain, &secret).await?;
    let details = json!({
        "has_secret": body["stripeSecretKey"].is_string(), "has_webhook": body["stripeWebhookSecret"].is_string(),
    });
    record(&app, me, &client, "setup_save_billing", Target::Everything, &details).await;
    answer(200, json!({ "ok": true }))
}

pub async fn policy(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    body: Json,
) -> Answer {
    let body = body.fields(&POLICY)?;
    // This is what signing up looks at.
    let mut config = signups::config(&app).await?;
    config["enabled"] = body["requireApproval"].clone();
    let plain = [("setup.require_signup_approval", &body["requireApproval"]), ("signup_approval", &config)];
    save(&app, me, &plain, &[]).await?;
    record(&app, me, &client, "setup_save_signup_policy", Target::Everything, &body).await;
    answer(200, json!({ "ok": true, "requireApproval": body["requireApproval"] }))
}

/// The tunnel and the first name in the configuration of `cloudflared`.
fn read_tunnel(text: &str) -> (Option<&str>, Option<&str>) {
    let find = |name: &str| {
        text.lines().find_map(|line| {
            let value = line.trim().trim_start_matches("- ").strip_prefix(name)?.strip_prefix(':')?.trim();
            (!value.is_empty() && !value.contains(char::is_whitespace)).then_some(value)
        })
    };
    let id = |id: &&str| id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    (find("tunnel").filter(id), find("hostname"))
}

pub async fn tunnel(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let path = var_os("PATH").unwrap_or_default();
    let installed = split_paths(&path).any(|folder| folder.join("cloudflared").is_file());
    let state = error_of(system("systemctl", &["is-active", "cloudflared"]).await);
    let active = state.is_ok_and(|state| state.trim() == "active");
    let config = tokio::fs::read_to_string("/etc/cloudflared/config.yml").await;
    let configured = config.as_ref().map_or_else(|error| error.kind() != std::io::ErrorKind::NotFound, |_| true);
    let config = config.unwrap_or_default();
    let (id, host) = read_tunnel(&config);
    let next = match (installed, configured, active) {
        (false, ..) => "install_cloudflared",
        (_, false, _) => "login_to_cloudflare",
        (.., false) => "start_cloudflared_service",
        _ => "configured",
    };
    answer(200, json!({
        "binaryInstalled": installed, "serviceActive": active, "tunnelConfigured": configured, "tunnelId": id,
        "tunnelHostname": host, "skipped": Settings::read(&app).await?.get("setup.cloudflare_skip") == &json!(true),
        "nextAction": next, "loginUrl": "https://dash.cloudflare.com/?to=/:account/networks/tunnels",
    }))
}

pub async fn set_tunnel(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    body: Json,
) -> Answer {
    let body = body.fields(&CLOUDFLARE)?;
    save(&app, me, &[("setup.cloudflare_skip", &json!(body["action"] == "skip"))], &[]).await?;
    record(&app, me, &client, "setup_save_cloudflare_choice", Target::Everything, &body).await;
    answer(200, json!({ "ok": true, "action": body["action"] }))
}

pub async fn complete(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, client: Client) -> Answer {
    save(&app, me, &[("setup_completed_at", &json!(iso(Utc::now())))], &[]).await?;
    record(&app, me, &client, "setup_completed", Target::Everything, &json!({})).await;
    answer(200, json!({ "ok": true }))
}

struct Settings(HashMap<String, Value>);

impl Settings {
    async fn read(app: &Shared) -> Result<Self, Failure> {
        const QUERY: &str =
            "SELECT key, value FROM platform_config WHERE key LIKE 'setup.%' OR key = 'setup_completed_at'";
        let rows = app.db.all(QUERY, &[]).await?;
        let pair = |mut row: Value| (row["key"].as_str().unwrap_or_default().to_owned(), row["value"].take());
        Ok(Self(rows.into_iter().map(pair).collect()))
    }

    fn get(&self, name: &str) -> &Value {
        self.0.get(name).unwrap_or(&Value::Null)
    }

    fn has(&self, name: &str) -> bool {
        self.get(name).as_str().is_some_and(|text| !text.is_empty() && text != "null")
    }

    fn hidden(&self, name: &str) -> Option<&'static str> {
        self.has(name).then_some("••••••••")
    }
}

pub async fn status(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let settings = Settings::read(&app).await?;
    let get = |name: &str| settings.get(name);
    let has = |name: &str| settings.has(name);
    let hidden = |name: &str| settings.hidden(name);
    answer(200, json!({
        "isPlatformAdmin": true,
        "setupCompleted": has("setup_completed_at"),
        "workspaceName": get("setup.workspace_name").as_str(),
        "setup_completed_at": get("setup_completed_at"),
        "fields_configured": {
            "ai_provider": has("setup.ai_provider"),
            "ai_provider_key": has("setup.ai_provider_key"),
            "google_oauth": has("setup.google_client_id"),
            "github_oauth": has("setup.github_client_id"),
            "supabase": has("setup.supabase_url"),
            "embedding_provider": has("setup.embedding_provider") && has("setup.embedding_api_key"),
        },
        "ai_provider": get("setup.ai_provider"),
        "ai_provider_base_url": get("setup.ai_provider_base_url"),
        "google_client_id": get("setup.google_client_id"),
        "github_client_id": get("setup.github_client_id"),
        "supabase_url": get("setup.supabase_url"),
        "embedding_provider": get("setup.embedding_provider"),
        "embedding_base_url": get("setup.embedding_base_url"),
        "embedding_model": get("setup.embedding_model"),
        "ai_provider_key": hidden("setup.ai_provider_key"),
        "google_client_secret": hidden("setup.google_client_secret"),
        "github_client_secret": hidden("setup.github_client_secret"),
        "supabase_service_role_key": hidden("setup.supabase_service_role_key"),
        "embedding_api_key": hidden("setup.embedding_api_key"),
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_configuration_of_a_tunnel_is_read() {
        let text = "tunnel: 11111111-2222-3333-4444-555555555555\ningress:\n  - hostname: a.example\n    service: x\n";
        assert_eq!(super::read_tunnel(text), (Some("11111111-2222-3333-4444-555555555555"), Some("a.example")));
        assert_eq!(super::read_tunnel("tunnel: x\n# hostname\n"), (None, None));
    }
}
