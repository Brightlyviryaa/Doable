//! The key of an AI provider that is in the environment when this program
//! starts, so that who sets the platform up need not write it down again.

use std::env::var;

use serde_json::{Map, json};

use crate::{App, db::json as stored, http::Failure, params};

/// The variable, the kind of provider, its address and a model to begin with.
/// The first one that is set counts. Names and addresses are as in
/// `packages/shared/src/ai/providers.json`.
const KNOWN: [(&str, &str, &str, &str); 19] = [
    ("ANTHROPIC_API_KEY", "anthropic", "", "claude-sonnet-4-6"),
    ("OPENAI_API_KEY", "openai", "", "gpt-4o"),
    ("GEMINI_API_KEY", "custom", "https://generativelanguage.googleapis.com/v1beta/openai/", "gemini-2.5-pro"),
    ("OPENROUTER_API_KEY", "custom", "https://openrouter.ai/api/v1", ""),
    ("TOGETHER_API_KEY", "custom", "https://api.together.xyz/v1", ""),
    ("FIREWORKS_API_KEY", "custom", "https://api.fireworks.ai/inference/v1", ""),
    ("OPENCODE_ZEN_API_KEY", "custom", "https://opencode.ai/zen/v1", ""),
    ("GROQ_API_KEY", "custom", "https://api.groq.com/openai/v1", ""),
    ("CEREBRAS_API_KEY", "custom", "https://api.cerebras.ai/v1", ""),
    ("DEEPSEEK_API_KEY", "custom", "https://api.deepseek.com", ""),
    ("MISTRAL_API_KEY", "custom", "https://api.mistral.ai/v1", ""),
    ("COHERE_API_KEY", "custom", "https://api.cohere.ai/compatibility/v1", ""),
    ("XAI_API_KEY", "custom", "https://api.x.ai/v1", ""),
    ("PERPLEXITY_API_KEY", "custom", "https://api.perplexity.ai", ""),
    ("DEEPINFRA_API_KEY", "custom", "https://api.deepinfra.com/v1/openai", ""),
    ("NVIDIA_API_KEY", "custom", "https://integrate.api.nvidia.com/v1", ""),
    ("MINIMAX_API_KEY", "custom", "https://api.minimax.io/v1", "MiniMax-M2.7"),
    ("MOONSHOT_API_KEY", "custom", "https://api.moonshot.ai/v1", ""),
    ("ZHIPU_API_KEY", "custom", "https://open.bigmodel.cn/api/paas/v4", ""),
];

/// Saves it, unless there is one.
pub async fn provider(app: &App, setting: impl Fn(&str) -> Option<String>) -> Result<(), Failure> {
    let found = KNOWN.iter().find_map(|one| setting(one.0).filter(|key| !key.trim().is_empty()).map(|key| (one, key)));
    let Some(((name, kind, url, model), key)) = found else { return Ok(()) };
    if !model.is_empty() {
        const MODEL: &str = "
            INSERT INTO platform_ai_defaults (plan, source, provider_model)
            SELECT plan, 'custom', $1 FROM unnest(ARRAY['free', 'pro', 'business', 'enterprise']) AS plan
            ON CONFLICT (plan) DO UPDATE SET source = EXCLUDED.source, provider_model = EXCLUDED.provider_model, updated_by = NULL
            WHERE coalesce(platform_ai_defaults.provider_model, '') = ''";
        app.db.all(MODEL, params![*model]).await?;
    }
    let mut settings = Map::new();
    for (name, value) in [("ai_provider", kind), ("ai_provider_base_url", url), ("ai_model", model)] {
        if !value.is_empty() {
            settings.insert(format!("setup.{name}"), json!(value));
        }
    }
    settings.insert("setup.ai_provider_key".into(), app.vault.seal(key.trim())?.into());
    // All of them or none: an address must not get the key of another one.
    const SAVE: &str = "
        INSERT INTO platform_config (key, value, updated_at) SELECT key, value, now() FROM jsonb_each($1::jsonb)
        WHERE NOT EXISTS (SELECT FROM platform_config WHERE key = 'setup.ai_provider_key' AND value <> 'null')
        ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now() RETURNING key";
    if !app.db.all(SAVE, params![stored(&settings.into())]).await?.is_empty() {
        tracing::info!("the AI provider of {name} is ready for the setup");
    }
    Ok(())
}

pub async fn provider_from_env(app: &App) {
    if let Err(error) = provider(app, |name| var(name).ok()).await {
        tracing::warn!("the AI provider in the environment is not used: {}", error.reason());
    }
}
