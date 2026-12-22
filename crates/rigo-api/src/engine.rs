//! Which service and model the AI uses, in this order: what the admin of a
//! workspace insists on, what a member chose, what is usual in the workspace, and
//! what the platform has for its plan.

use std::time::Duration;

use rigo_agent::{SessionConfig, Error, engine::{Azure, Provider}};
use serde_json::Value;
use uuid::Uuid;

use crate::{Shared, http::Failure, newcomers::give_ai, params, social::setting};

#[derive(Default)]
pub struct Engine {
    pub model: Option<String>,
    /// A row for `ai_providers::service`.
    pub provider: Option<Value>,
    /// Of an account of GitHub Copilot, when that is used instead.
    pub token: Option<String>,
    /// Which provider or account that is.
    pub id: Option<String>,
}

impl Engine {
    pub fn is_none(&self) -> bool {
        self.provider.is_none() && self.token.is_none()
    }

    pub fn provider(&self) -> Option<Provider> {
        let row = self.provider.as_ref()?;
        let text = |name: &str| row[name].as_str().filter(|text| !text.is_empty()).map(str::to_owned);
        Some(Provider {
            kind: text("provider_type"),
            wire_api: text("wire_api"),
            base_url: text("base_url").unwrap_or_default(),
            api_key: text("key"),
            bearer_token: text("bearer"),
            azure: text("azure_api_version").map(|version| Azure { api_version: Some(version) }),
        })
    }

    /// Asks it something in a conversation of its own.
    pub async fn ask(&self, app: &Shared, rules: &str, question: &str, limit: Duration) -> Result<String, Error> {
        let provider = self.provider().map(|provider| app.gemini.lead(provider, "ask"));
        // An engine works for one account at a time.
        let name = self.token.as_ref().map_or_else(|| "ask".into(), |token| format!("ask:{:x}", digest(token)));
        let engine = app.ai.engines.get(&name, self.token.as_deref()).await?;
        let config = SessionConfig {
            model: self.model.clone(),
            provider,
            system_prompt: Some(rules.into()),
            ..SessionConfig::default()
        };
        let session = engine.create_session(config).await?;
        let answer = session.ask(question, limit).await;
        // It would stay on the disk.
        if let Err(error) = engine.delete_session(session.id()).await {
            tracing::warn!("a conversation of the AI was not deleted: {error}");
        }
        answer
    }
}

/// Tells accounts apart, without showing their tokens.
fn digest(token: &str) -> u64 {
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, token.as_bytes());
    u64::from_be_bytes(digest.as_ref()[..8].try_into().expect("32 bytes"))
}

/// A provider that is in use, with its keys. One of another workspace only when
/// the platform chose it.
async fn open(app: &Shared, id: &str, workspace: Option<Uuid>) -> Result<Option<Value>, Failure> {
    const QUERY: &str = "
        SELECT provider_type, base_url, wire_api, azure_api_version, preset_id,
          pgp_sym_decrypt(encrypted_api_key::bytea, $2) AS key,
          pgp_sym_decrypt(encrypted_bearer_token::bytea, $2) AS bearer
        FROM ai_providers WHERE id = $1 AND is_valid AND ($3::uuid IS NULL OR workspace_id = $3)";
    Ok(app.db.one(QUERY, params![id, &app.ai.passphrase, workspace]).await?)
}

/// The token of an account that works, under the same rule.
async fn sign_in(app: &Shared, id: &str, workspace: Option<Uuid>) -> Result<Option<String>, Failure> {
    const QUERY: &str = "
        SELECT pgp_sym_decrypt(encrypted_token::bytea, $2) AS token FROM github_copilot_accounts
        WHERE id = $1 AND is_valid AND ($3::uuid IS NULL OR workspace_id = $3)";
    let row = app.db.one(QUERY, params![id, &app.ai.passphrase, workspace]).await?;
    Ok(row.and_then(|row| row["token"].as_str().map(str::to_owned)))
}

/// What was chosen, before it is looked up.
#[derive(Default)]
struct Choice<'a> {
    provider: Option<&'a str>,
    account: Option<&'a str>,
    model: Option<&'a str>,
    platform: bool,
}

impl Choice<'_> {
    fn is_none(&self) -> bool {
        self.provider.is_none() && self.account.is_none()
    }
}

fn choose(row: &Value) -> Choice<'_> {
    let text = |name: &str| row[name].as_str().filter(|text| !text.is_empty());
    let mut choice = Choice::default();
    if row["enforce_ai"] == true {
        choice.provider = text("enforced_provider_id");
        choice.account = text("enforced_copilot_account_id");
        choice.model = text("enforced_model");
    } else {
        // What someone chose may be gone.
        if text("source") == Some("custom") {
            choice.provider = text("provider_id");
            choice.model = text("provider_model");
        } else {
            choice.account = text("copilot_account_id");
            choice.model = text("copilot_model");
        }
        if choice.is_none() {
            (choice.provider, choice.account, choice.model) = if text("default_source") == Some("custom") {
                (text("default_provider_id"), None, text("default_provider_model"))
            } else {
                (None, text("default_copilot_account_id"), text("default_copilot_model"))
            };
        }
    }
    if choice.is_none() {
        let custom = text("plan_source") == Some("custom") && row["plan_provider_id"].is_string();
        let model = if custom {
            choice.provider = text("plan_provider_id");
            text("plan_provider_model")
        } else {
            choice.account = text("plan_copilot_account_id");
            text("plan_copilot_model").filter(|_| choice.account.is_some())
        };
        choice.model = choice.model.or(model);
        choice.platform = !choice.is_none();
    }
    choice
}

/// What someone wants for one message, instead of what they usually have.
#[derive(Clone, Copy, Default)]
pub struct Wish<'a> {
    pub provider: Option<&'a str>,
    pub account: Option<&'a str>,
    pub model: Option<&'a str>,
}

pub async fn engine(app: &Shared, workspace: Uuid, user: Option<Uuid>) -> Result<Engine, Failure> {
    engine_for(app, workspace, user, Wish::default()).await
}

pub async fn engine_for(app: &Shared, workspace: Uuid, user: Option<Uuid>, wish: Wish<'_>) -> Result<Engine, Failure> {
    const QUERY: &str = "
        SELECT w.plan, w.owner_id, s.enforce_ai, s.enforced_provider_id, s.enforced_copilot_account_id, s.enforced_model,
          s.default_source, s.default_provider_id, s.default_provider_model, s.default_copilot_account_id,
          s.default_copilot_model, u.source, u.provider_id, u.provider_model, u.copilot_account_id, u.copilot_model,
          p.source AS plan_source, p.provider_id AS plan_provider_id, p.provider_model AS plan_provider_model,
          p.copilot_account_id AS plan_copilot_account_id, p.copilot_model AS plan_copilot_model
        FROM workspaces w
        LEFT JOIN workspace_ai_settings s ON s.workspace_id = w.id
        LEFT JOIN user_ai_preferences u ON u.workspace_id = w.id AND u.user_id = $2
        LEFT JOIN platform_ai_defaults p ON p.plan = w.plan::text
        WHERE w.id = $1";
    let find = async || Ok::<_, Failure>(app.db.one(QUERY, params![workspace, user]).await?.unwrap_or_default());
    let mut row = find().await?;
    // A key of the workspace, not one that another member has for themselves.
    let mine = if row["enforce_ai"] != true && (wish.provider.is_some() || wish.account.is_some()) {
        const MINE: &str = "
            SELECT (SELECT id FROM ai_providers WHERE id::text = $1 AND workspace_id = $3
                AND (scope = 'workspace' OR owner_user_id = $4)) AS provider,
              (SELECT id FROM github_copilot_accounts WHERE id::text = $2 AND workspace_id = $3
                AND (scope = 'workspace' OR owner_user_id = $4)) AS account";
        app.db.one(MINE, params![wish.provider, wish.account, workspace, user]).await?.unwrap_or_default()
    } else {
        Value::Null
    };
    // The setup may have a key that no workspace has yet.
    let unused = row["plan_source"] == "custom" && row["plan_provider_model"].is_string();
    if choose(&row).is_none() && unused {
        let [owner, plan] = ["owner_id", "plan"].map(|name| row[name].as_str().unwrap_or_default());
        match give_ai(app, &workspace.to_string(), owner, plan).await {
            Err(Failure::Internal(error)) => tracing::error!("a workspace has no AI: {error}"),
            _ => row = find().await?,
        }
    }
    let mut choice = choose(&row);
    if row["enforce_ai"] != true {
        let wanted = Choice {
            provider: mine["provider"].as_str(),
            account: mine["account"].as_str().filter(|_| mine["provider"].is_null()),
            ..Choice::default()
        };
        if !wanted.is_none() {
            choice = wanted;
        }
        choice.model = wish.model.or(choice.model);
    }
    look_up(app, &choice, workspace).await
}

async fn look_up(app: &Shared, choice: &Choice<'_>, workspace: Uuid) -> Result<Engine, Failure> {
    let workspace = (!choice.platform).then_some(workspace);
    let provider = match choice.provider {
        Some(id) => open(app, id, workspace).await?,
        None => None,
    };
    let token = match choice.account {
        Some(id) if provider.is_none() => sign_in(app, id, workspace).await?,
        _ => None,
    };
    let id = choice.provider.filter(|_| provider.is_some()).or(choice.account.filter(|_| token.is_some()));
    Ok(Engine { model: choice.model.map(str::to_owned), id: id.map(str::to_owned), provider, token })
}

/// What a workspace wants to have suggestions from, or what it uses anyway.
pub async fn suggester(app: &Shared, workspace: Uuid) -> Result<Engine, Failure> {
    const QUERY: &str = "
        SELECT enforce_ai, suggestion_source, suggestion_provider_id, suggestion_provider_model,
          suggestion_copilot_account_id, suggestion_copilot_model
        FROM workspace_ai_settings WHERE workspace_id = $1";
    let row = app.db.one(QUERY, params![workspace]).await?.unwrap_or_default();
    let text = |name: &str| row[name].as_str().filter(|text| !text.is_empty());
    let mut choice = Choice::default();
    if text("suggestion_source") == Some("custom") {
        choice.provider = text("suggestion_provider_id");
        choice.model = text("suggestion_provider_model");
    } else {
        choice.account = text("suggestion_copilot_account_id");
        choice.model = text("suggestion_copilot_model");
    }
    let enforced = row["enforce_ai"] == true;
    let mut found = Engine::default();
    if !enforced && !choice.is_none() {
        found = look_up(app, &choice, workspace).await?;
    }
    if found.is_none() {
        found = engine(app, workspace, None).await?;
        // The models that write code cost more.
        found.model = found.model.filter(|_| enforced || found.token.is_none());
    }
    found.model = found.model.or_else(|| Some("gpt-4o-mini".into()));
    Ok(found)
}

/// What makes embeddings for the app of a project: `given` for the project, usual in
/// the workspace, or of the platform. `model` is that of the project.
pub async fn embedder(
    app: &Shared,
    workspace: Uuid,
    given: Option<&str>,
    model: Option<&str>,
) -> Result<Option<(Value, String)>, Failure> {
    const USUAL: &str = "text-embedding-004";
    if let Some(id) = given
        && let Some(provider) = open(app, id, Some(workspace)).await?
    {
        return Ok(Some((provider, model.unwrap_or(USUAL).to_owned())));
    }
    const QUERY: &str = "
        SELECT default_embedding_provider_id AS id, default_embedding_model AS model
        FROM workspace_ai_settings WHERE workspace_id = $1";
    let usual = app.db.one(QUERY, params![workspace]).await?.unwrap_or_default();
    if let Some(id) = usual["id"].as_str()
        && let Some(provider) = open(app, id, Some(workspace)).await?
    {
        return Ok(Some((provider, model.or(usual["model"].as_str()).unwrap_or(USUAL).to_owned())));
    }
    let [url, usual, key] = [
        setting(app, "setup.embedding_base_url").await?,
        setting(app, "setup.embedding_model").await?,
        setting(app, "setup.embedding_api_key").await?,
    ];
    let (Some(url), Some(usual), Some(key)) = (url, usual, key) else { return Ok(None) };
    let provider = serde_json::json!({ "provider_type": "openai", "base_url": url, "key": app.vault.unseal(&key)? });
    Ok(Some((provider, model.map_or(usual, str::to_owned))))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn who_decides_about_the_ai() {
        let mut row = json!({
            "plan_source": "custom", "plan_provider_id": "p", "plan_provider_model": "of the plan",
            "default_source": "copilot", "source": "copilot",
        });
        let chosen = |row: &Value| {
            let choice = choose(row);
            let id = choice.provider.or(choice.account).unwrap_or_default().to_owned();
            (id, choice.model.unwrap_or_default().to_owned(), choice.platform)
        };
        assert_eq!(chosen(&row), ("p".into(), "of the plan".into(), true));
        row["default_source"] = "custom".into();
        row["default_provider_id"] = "w".into();
        row["default_provider_model"] = "of the workspace".into();
        assert_eq!(chosen(&row), ("w".into(), "of the workspace".into(), false));
        row["copilot_account_id"] = "u".into();
        assert_eq!(chosen(&row), ("u".into(), String::new(), false));
        row["enforce_ai"] = true.into();
        row["enforced_provider_id"] = "a".into();
        assert_eq!(chosen(&row).0, "a");
    }
}
