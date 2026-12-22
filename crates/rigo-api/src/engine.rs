//! Which service and model the AI uses, in this order: what the admin of a
//! workspace insists on, what a member chose, what is usual in the workspace, and
//! what the platform has for its plan.

use serde_json::Value;
use uuid::Uuid;

use crate::{Shared, http::Failure, newcomers::give_ai, params, social::setting};

#[derive(Default)]
pub struct Engine {
    pub model: Option<String>,
    /// A row for `ai_providers::service`. Without it, there is none, or it is an
    /// account of GitHub Copilot.
    pub provider: Option<Value>,
}

/// A provider that is in use, with its keys. One of another workspace only when
/// the platform chose it.
async fn open(app: &Shared, id: &str, workspace: Option<Uuid>) -> Result<Option<Value>, Failure> {
    const QUERY: &str = "
        SELECT provider_type, base_url, azure_api_version, preset_id,
          pgp_sym_decrypt(encrypted_api_key::bytea, $2) AS key,
          pgp_sym_decrypt(encrypted_bearer_token::bytea, $2) AS bearer
        FROM ai_providers WHERE id = $1 AND is_valid AND ($3::uuid IS NULL OR workspace_id = $3)";
    Ok(app.db.one(QUERY, params![id, &app.ai.passphrase, workspace]).await?)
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

pub async fn engine(app: &Shared, workspace: Uuid, user: Option<Uuid>) -> Result<Engine, Failure> {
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
    // The setup may have a key that no workspace has yet.
    let unused = row["plan_source"] == "custom" && row["plan_provider_model"].is_string();
    if choose(&row).is_none() && unused {
        let [owner, plan] = ["owner_id", "plan"].map(|name| row[name].as_str().unwrap_or_default());
        match give_ai(app, &workspace.to_string(), owner, plan).await {
            Err(Failure::Internal(error)) => tracing::error!("a workspace has no AI: {error}"),
            _ => row = find().await?,
        }
    }
    let choice = choose(&row);
    let provider = match choice.provider {
        Some(id) => open(app, id, (!choice.platform).then_some(workspace)).await?,
        None => None,
    };
    Ok(Engine { model: choice.model.map(str::to_owned), provider })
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
