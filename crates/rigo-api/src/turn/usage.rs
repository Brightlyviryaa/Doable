//! Counts what a turn uses, and what that costs.

use rigo_common::db::Error;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{db::Db, params};

/// Whose it is.
pub struct Payer {
    pub user: Uuid,
    pub workspace: String,
    pub project: Uuid,
    pub mode: String,
    /// `byok` or `copilot`.
    pub how: &'static str,
    pub label: String,
    pub provider: Option<String>,
}

#[derive(Default)]
pub struct Usage {
    pub read: i64,
    pub written: i64,
    pub thought: i64,
    made: i64,
    reused: i64,
    pub cost: f64,
    took: i64,
    first: Option<i64>,
    pub model: String,
    tools: i64,
    /// Of them, those that are not counted yet.
    new_tools: i64,
}

fn number(data: &Value, names: &[&str]) -> Option<i64> {
    names.iter().find_map(|name| data[*name].as_f64()).map(|number| number.clamp(0.0, 1e9).round() as i64)
}

impl Usage {
    pub fn tool(&mut self) {
        self.tools += 1;
        self.new_tools += 1;
    }

    /// One answer of a model, as the `assistant.usage` event says.
    pub async fn add(&mut self, db: &Db, payer: &Payer, session: &str, data: &Value) -> Result<(), Error> {
        let of = |names: &[&str]| number(data, names).unwrap_or(0);
        let read = of(&["inputTokens", "promptTokens"]);
        let written = of(&["outputTokens", "completionTokens"]);
        let thought = of(&["reasoningTokens", "thinkingTokens"]);
        let reused = of(&["cacheReadTokens", "cacheReadInputTokens"]);
        let made = of(&["cacheWriteTokens", "cacheCreationInputTokens"]);
        let took = of(&["duration", "durationMs"]);
        let first = number(data, &["ttftMs", "timeToFirstToken"]);
        self.read += read;
        self.written += written;
        self.thought += thought;
        self.reused += reused;
        self.made += made;
        self.took += took;
        self.first = self.first.or(first);
        if let Some(model) = data["model"].as_str().filter(|model| !model.is_empty()) {
            model.clone_into(&mut self.model);
        }
        let tools = std::mem::take(&mut self.new_tools);
        // Prices are for `claude-x-4-6`, where a model may be `claude-x-4.6-2026`.
        const QUERY: &str = "
            WITH given AS (
              SELECT $1::uuid AS user_id, $2::uuid AS workspace_id, $3::uuid AS project_id, $5::text AS provider,
                coalesce(nullif($6, ''), 'unknown') AS model, $7::int AS read, $8::int AS written, $9::int AS thought,
                $10::int AS reused, $11::int AS made, $12::int AS took, $14::int AS tools
            ), price AS (
              SELECT read / 1e6 * input_cost_per_1m + written / 1e6 * output_cost_per_1m
                + thought / 1e6 * coalesce(thinking_cost_per_1m, 0)
                + made / 1e6 * coalesce(cache_creation_cost_per_1m, 0)
                + reused / 1e6 * coalesce(cache_read_cost_per_1m, 0) AS cost
              FROM model_pricing, given
              WHERE is_active AND (starts_with(model, model_id) OR starts_with(replace(model, '.', '-'), model_id))
              ORDER BY length(model_id) DESC LIMIT 1
            ), it AS (
              SELECT given.*, coalesce((SELECT cost FROM price), $15::numeric, 0) AS cost FROM given
            ), logged AS (
              INSERT INTO ai_usage_log (user_id, workspace_id, project_id, session_id, provider, provider_label, model,
                mode, prompt_tokens, completion_tokens, thinking_tokens, cached_tokens, total_tokens, tool_call_count,
                cache_creation_tokens, cache_read_tokens, estimated_cost_usd, duration_ms, ttft_ms, tokens_available,
                byok_provider_id, is_local)
              SELECT user_id, workspace_id, project_id, $4::uuid, provider, $16, model, $17, read, written, thought,
                reused, read + written, tools, made, reused, cost, nullif(took, 0), $13::int, read + written > 0,
                $18::uuid, false
              FROM it
            ), daily AS (
              INSERT INTO ai_usage_daily AS old (date, user_id, workspace_id, project_id, provider, model,
                request_count, total_prompt_tokens, total_completion_tokens, total_thinking_tokens, total_tokens,
                total_cost_usd, total_duration_ms, avg_tokens_per_request, tool_call_count)
              SELECT current_date, user_id, workspace_id, project_id, provider, model, 1, read, written, thought,
                read + written, cost, took, read + written, tools FROM it
              ON CONFLICT (date, user_id, workspace_id,
                coalesce(project_id, '00000000-0000-0000-0000-000000000000'::uuid), provider, model)
              DO UPDATE SET
                request_count = old.request_count + 1,
                total_prompt_tokens = old.total_prompt_tokens + excluded.total_prompt_tokens,
                total_completion_tokens = old.total_completion_tokens + excluded.total_completion_tokens,
                total_thinking_tokens = old.total_thinking_tokens + excluded.total_thinking_tokens,
                total_tokens = old.total_tokens + excluded.total_tokens,
                total_cost_usd = old.total_cost_usd + excluded.total_cost_usd,
                total_duration_ms = old.total_duration_ms + excluded.total_duration_ms,
                avg_tokens_per_request = (old.total_tokens + excluded.total_tokens) / (old.request_count + 1),
                tool_call_count = old.tool_call_count + excluded.tool_call_count
            ), monthly AS (
              INSERT INTO ai_usage_monthly AS old (month, user_id, workspace_id, project_id, provider, model,
                request_count, total_prompt_tokens, total_completion_tokens, total_thinking_tokens, total_tokens,
                total_cost_usd, total_duration_ms, avg_tokens_per_request, tool_call_count)
              SELECT date_trunc('month', current_date)::date, user_id, workspace_id, project_id, provider, model, 1,
                read, written, thought, read + written, cost, took, read + written, tools FROM it
              ON CONFLICT (month, user_id, workspace_id,
                coalesce(project_id, '00000000-0000-0000-0000-000000000000'::uuid), provider, model)
              DO UPDATE SET
                request_count = old.request_count + 1,
                total_prompt_tokens = old.total_prompt_tokens + excluded.total_prompt_tokens,
                total_completion_tokens = old.total_completion_tokens + excluded.total_completion_tokens,
                total_thinking_tokens = old.total_thinking_tokens + excluded.total_thinking_tokens,
                total_tokens = old.total_tokens + excluded.total_tokens,
                total_cost_usd = old.total_cost_usd + excluded.total_cost_usd,
                total_duration_ms = old.total_duration_ms + excluded.total_duration_ms,
                avg_tokens_per_request = (old.total_tokens + excluded.total_tokens) / (old.request_count + 1),
                tool_call_count = old.tool_call_count + excluded.tool_call_count
            )
            SELECT cost::float8 AS cost FROM it";
        let cost = data["cost"].as_f64().filter(|cost| cost.is_finite());
        let values = params![
            payer.user, &payer.workspace, payer.project, session, payer.how, &self.model, read, written, thought, reused,
            made, took, first, tools, cost, &payer.label, &payer.mode, payer.provider.as_deref(),
        ];
        let row = db.one(QUERY, values).await?;
        self.cost += row.and_then(|row| row["cost"].as_f64()).unwrap_or(0.0);
        Ok(())
    }

    /// For the browser, if anything is known.
    pub fn shown(&self) -> Option<Value> {
        (self.read + self.written > 0).then(|| json!({
            "promptTokens": self.read, "completionTokens": self.written, "thinkingTokens": self.thought,
            "cacheCreationTokens": self.made, "cacheReadTokens": self.reused, "totalTokens": self.read + self.written,
            "toolCallCount": self.tools, "estimatedCostUsd": self.cost, "durationMs": self.took, "ttftMs": self.first,
            "model": self.model, "tokensAvailable": true,
        }))
    }
}
