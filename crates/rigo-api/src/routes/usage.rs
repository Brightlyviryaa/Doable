//! What AI has cost, for a user, a workspace and the whole platform.
//!
//! Postgres does the adding up, so that the memory used here does not grow with
//! the log.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{check_admin, check_member, whole_number};
use crate::{
    Shared,
    db::{Param, iso},
    http::{Answer, Failure, User, answer, data, fail},
    params,
};

type Asked = Query<HashMap<String, String>>;

/// Reads what the web app and people write, a subset of what `new Date()` does.
pub fn date(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        return Some(time.to_utc());
    }
    let day = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok().and_then(|day| day.and_hms_opt(0, 0, 0));
    let time = || {
        ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M"]
            .iter()
            .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
    };
    day.or_else(time).map(|time| time.and_utc())
}

enum Since {
    Month,
    ThirtyDays,
}

/// From when, and until when.
fn range(asked: &HashMap<String, String>, since: Since) -> [String; 2] {
    let now = Utc::now();
    let start = match since {
        Since::Month => now.date_naive().with_day(1).and_then(|day| day.and_hms_opt(0, 0, 0)).map(|day| day.and_utc()),
        Since::ThirtyDays => Some(now - Duration::days(30)),
    };
    let given = |name: &str| asked.get(name).and_then(|text| date(text));
    [given("from").or(start).unwrap_or(now), given("to").unwrap_or(now)].map(iso)
}

fn limit(asked: &HashMap<String, String>, usual: i64, most: i64) -> i64 {
    match asked.get("limit").and_then(|text| whole_number(text)) {
        None | Some(0) => usual,
        Some(limit) => limit.clamp(1, most),
    }
}

async fn check_platform_admin(app: &Shared, user: Uuid) -> Result<(), Failure> {
    const QUERY: &str = "SELECT id FROM users WHERE id = $1 AND is_platform_admin";
    match app.db.one(QUERY, params![user]).await? {
        Some(_) => Ok(()),
        None => fail(403, "Requires platform admin access"),
    }
}

// The columns most queries share. `log` is the table of what was used.
macro_rules! requests { () => { "count(*)::int AS \"requestCount\"" }; }
macro_rules! tokens { () => { "coalesce(sum(log.total_tokens), 0)::float8 AS \"totalTokens\"" }; }
macro_rules! cost { () => { "coalesce(sum(log.estimated_cost_usd), 0)::float8 AS \"totalCostUsd\"" }; }
macro_rules! person {
    () => { "log.user_id AS \"userId\", u.email, nullif(u.display_name, '') AS \"displayName\"" };
}
macro_rules! parts {
    () => {
        "coalesce(sum(log.prompt_tokens), 0)::float8 AS \"promptTokens\",
         coalesce(sum(log.completion_tokens), 0)::float8 AS \"completionTokens\""
    };
}
macro_rules! thinking { () => { "coalesce(sum(log.thinking_tokens), 0)::float8 AS \"thinkingTokens\"" }; }
macro_rules! rest {
    () => {
        "coalesce(sum(log.credits_consumed), 0)::float8 AS \"totalCredits\",
         coalesce(sum(log.tool_call_count), 0)::float8 AS \"toolCallCount\""
    };
}
macro_rules! users { () => { "ai_usage_log log JOIN users u ON u.id = log.user_id" }; }
macro_rules! in_workspace {
    () => { "log.workspace_id = $1 AND log.created_at >= $2 AND log.created_at <= $3" };
}
macro_rules! by_user {
    () => { concat!(in_workspace!(), " AND log.user_id = $4") };
}
macro_rules! anywhere { () => { "log.created_at >= $1 AND log.created_at <= $2" }; }

/// Of the user, in the period and in the part of it that is this week or today.
pub async fn mine(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>, Query(asked): Asked) -> Answer {
    check_member(&app, &workspace, user).await?;
    let [from, to] = range(&asked, Since::Month);
    // Weeks start on Sunday here.
    const QUERY: &str = concat!(
        "SELECT part.name, count(log.id)::int AS \"requestCount\", ",
        tokens!(), ", ", parts!(), ", ", thinking!(), ", ", cost!(), ", ", rest!(), ",
          coalesce(avg(coalesce(log.duration_ms, 0)), 0)::int AS \"avgDurationMs\"
        FROM (VALUES
          ('today', date_trunc('day', now(), 'UTC')),
          ('thisWeek', date_trunc('week', now() + interval '1 day', 'UTC') - interval '1 day'),
          ('thisMonth', '-infinity')
        ) part (name, start)
        LEFT JOIN ai_usage_log log ON log.created_at >= part.start AND ", by_user!(), "
        GROUP BY part.name"
    );
    let mut summary = json!({});
    for mut row in app.db.all(QUERY, params![&workspace, &from, &to, user]).await? {
        if let Value::String(name) = row["name"].take() {
            row.as_object_mut().map(|row| row.remove("name"));
            summary[name] = row;
        }
    }
    data(summary)
}

pub async fn history(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    Query(asked): Asked,
) -> Answer {
    check_member(&app, &workspace, user).await?;
    let [from, to] = range(&asked, Since::ThirtyDays);
    let unit = asked.get("groupBy").map_or("day", String::as_str);
    if !["day", "week", "month"].contains(&unit) {
        return fail(400, "groupBy must be day, week, or month");
    }
    // The day is written the way JavaScript does, which the web app reads.
    const QUERY: &str = concat!(
        "SELECT to_char(date_trunc($5, log.created_at, 'UTC') AT TIME ZONE 'UTC',
            'Dy Mon DD YYYY \"00:00:00 GMT+0000 (Coordinated Universal Time)\"') AS period, ",
        requests!(), ", ", tokens!(), ", ", cost!(), "
        FROM ai_usage_log log WHERE ", by_user!(), "
        GROUP BY date_trunc($5, log.created_at, 'UTC') ORDER BY date_trunc($5, log.created_at, 'UTC')"
    );
    data(json!({ "periods": app.db.all(QUERY, params![&workspace, &from, &to, user, unit]).await? }))
}

pub async fn hourly(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    Query(asked): Asked,
) -> Answer {
    check_member(&app, &workspace, user).await?;
    let [from, to] = range(&asked, Since::ThirtyDays);
    const QUERY: &str = concat!(
        "SELECT hour, count(log.id)::int AS \"requestCount\", ", tokens!(), ", ", cost!(), "
        FROM generate_series(0, 23) hour
        LEFT JOIN ai_usage_log log ON extract(hour FROM log.created_at AT TIME ZONE 'UTC') = hour AND ", by_user!(), "
        GROUP BY hour ORDER BY hour"
    );
    data(app.db.all(QUERY, params![&workspace, &from, &to, user]).await?)
}

pub async fn token_split(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    Query(asked): Asked,
) -> Answer {
    check_member(&app, &workspace, user).await?;
    let [from, to] = range(&asked, Since::Month);
    const QUERY: &str = concat!(
        "SELECT ", parts!(), ", ", thinking!(), ",
          coalesce(sum(log.cached_tokens), 0)::float8 AS \"cachedTokens\"
        FROM ai_usage_log log WHERE ", by_user!()
    );
    data(app.db.one(QUERY, params![&workspace, &from, &to, user]).await?.unwrap_or_default())
}

pub async fn credits(State(app): State<Shared>, User(user): User, Path(workspace): Path<String>) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        SELECT daily_credits_used AS \"todayCredits\", monthly_credits_used AS \"monthCredits\",
          daily_credits AS \"dailyLimit\", monthly_credits AS \"monthlyLimit\", plan_type AS \"planType\"
        FROM credit_balances WHERE workspace_id = $1 AND user_id = $2";
    let none = || json!({ "todayCredits": 0, "monthCredits": 0, "dailyLimit": 5, "monthlyLimit": 0, "planType": "free" });
    data(app.db.one(QUERY, params![&workspace, user]).await?.unwrap_or_else(none))
}

pub async fn breakdown(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    Query(asked): Asked,
) -> Answer {
    check_member(&app, &workspace, user).await?;
    let [from, to] = range(&asked, Since::ThirtyDays);
    macro_rules! by {
        ($key:literal, $group:literal, $join:literal) => {
            concat!(
                "SELECT ", $key, ", ", requests!(), ", ", tokens!(), ", ", cost!(),
                " FROM ai_usage_log log ", $join, " WHERE ", by_user!(),
                " GROUP BY ", $group, " ORDER BY \"totalCostUsd\" DESC, key LIMIT 50",
            )
        };
    }
    const PROJECT: &str = by!(
        "coalesce(log.project_id::text, 'no-project') AS key, nullif(p.name, '') AS label",
        "log.project_id, p.name",
        "LEFT JOIN projects p ON p.id = log.project_id"
    );
    const MODEL: &str = by!("coalesce(log.model, 'unknown') AS key", "log.model", "");
    const MODE: &str = by!("coalesce(log.mode, 'default') AS key", "log.mode", "");

    let mut answer = json!({});
    for (name, query) in [("byProject", PROJECT), ("byModel", MODEL), ("byMode", MODE)] {
        let mut rows = app.db.all(query, params![&workspace, &from, &to, user]).await?;
        for row in rows.iter_mut().filter_map(Value::as_object_mut) {
            row.retain(|_, value| !value.is_null());
        }
        answer[name] = rows.into();
    }
    data(answer)
}

/// The routes for admins of a workspace differ in their query only.
async fn of_workspace(
    app: Shared,
    user: Uuid,
    workspace: String,
    asked: HashMap<String, String>,
    query: &'static str,
) -> Result<Vec<Value>, Failure> {
    check_admin(&app, &workspace, user).await?;
    let [from, to] = range(&asked, Since::Month);
    let mut values = vec![Param::from(&workspace), Param::from(&from), Param::from(&to)];
    if query.ends_with("$4") {
        values.push(limit(&asked, 10, 100).into());
    }
    Ok(app.db.all(query, &values).await?)
}

async fn of_platform(
    app: Shared,
    user: Uuid,
    asked: HashMap<String, String>,
    query: &'static str,
) -> Result<Vec<Value>, Failure> {
    check_platform_admin(&app, user).await?;
    let [from, to] = range(&asked, Since::Month);
    let mut values = vec![Param::from(&from), Param::from(&to)];
    if query.ends_with("$3") {
        values.push(limit(&asked, 50, 200).into());
    }
    Ok(app.db.all(query, &values).await?)
}

macro_rules! of_workspace {
    ($($name:ident: $query:expr;)*) => {$(
        pub async fn $name(
            State(app): State<Shared>,
            User(user): User,
            Path(workspace): Path<String>,
            Query(asked): Asked,
        ) -> Answer {
            data(of_workspace(app, user, workspace, asked, $query).await?)
        }
    )*};
}

macro_rules! summary {
    ($more:literal, $which:expr) => {
        concat!(
            "SELECT ", requests!(), ", ", tokens!(), ", ", parts!(), ", ", thinking!(), ", ", cost!(), ", ", rest!(),
            ", coalesce(avg(log.duration_ms), 0)::int AS \"avgDurationMs\"", $more,
            " FROM ai_usage_log log WHERE ", $which,
        )
    };
}

pub async fn workspace(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    Query(asked): Asked,
) -> Answer {
    data(of_workspace(app, user, workspace, asked, summary!("", in_workspace!())).await?.pop().unwrap_or_default())
}

of_workspace! {
    members: concat!(
        "SELECT ", person!(), ", ", requests!(), ", ", tokens!(), ", ", cost!(), " FROM ", users!(), " WHERE ",
        in_workspace!(), " GROUP BY log.user_id, u.email, u.display_name ORDER BY \"totalCostUsd\" DESC, email"
    );
    providers: concat!(
        "SELECT provider, nullif(provider_label, '') AS \"providerLabel\", ",
        requests!(), ", ", tokens!(), ", ", cost!(), ", count(DISTINCT model)::int AS \"uniqueModels\"
         FROM ai_usage_log log WHERE ", in_workspace!(),
        " GROUP BY provider, provider_label ORDER BY \"totalCostUsd\" DESC, provider, provider_label"
    );
    member_models: concat!(
        "SELECT ", person!(), ", log.model, ", requests!(), ", ", tokens!(), ", ", cost!(), " FROM ", users!(),
        " WHERE log.model IS NOT NULL AND ", in_workspace!(),
        " GROUP BY log.user_id, u.email, u.display_name, log.model ORDER BY \"totalTokens\" DESC, email, model"
    );
    copilot_accounts: concat!(
        "SELECT account.id AS \"copilotAccountId\", account.label, account.github_login AS \"githubLogin\",
           log.user_id AS \"userId\", u.email AS \"userEmail\", nullif(u.display_name, '') AS \"userDisplayName\", ",
        requests!(), ", ", tokens!(), ", ", cost!(), " FROM ", users!(),
        " JOIN github_copilot_accounts account ON account.id = log.copilot_account_id WHERE ", in_workspace!(),
        " GROUP BY account.id, log.user_id, u.email, u.display_name ORDER BY \"totalCostUsd\" DESC, email"
    );
    top_consumers: concat!(
        "SELECT ", person!(), ", ", tokens!(), ", ", parts!(), ", ", thinking!(), ", ", cost!(), ", ", requests!(),
        " FROM ", users!(), " WHERE ", in_workspace!(),
        " GROUP BY log.user_id, u.email, u.display_name ORDER BY \"totalTokens\" DESC, email LIMIT $4"
    );
}

pub async fn platform(State(app): State<Shared>, User(user): User, Query(asked): Asked) -> Answer {
    const QUERY: &str = summary!(
        ", count(DISTINCT workspace_id)::int AS \"workspaceCount\", count(DISTINCT user_id)::int AS \"userCount\"",
        anywhere!()
    );
    data(of_platform(app, user, asked, QUERY).await?.pop().unwrap_or_default())
}

macro_rules! of_platform {
    ($($name:ident: $query:expr;)*) => {$(
        pub async fn $name(State(app): State<Shared>, User(user): User, Query(asked): Asked) -> Answer {
            data(of_platform(app, user, asked, $query).await?)
        }
    )*};
}

/// Accounts that are the same but linked to several workspaces count as one:
/// `$same` is what they have in common, `$names` how it is answered.
macro_rules! accounts {
    ($table:literal, $reference:literal, $names:literal, $same:literal, $one:literal, $other:literal) => {
        concat!(
            "SELECT ", $names, ", array_agg(DISTINCT w.name ORDER BY w.name) AS \"workspaceNames\",
               count(DISTINCT account.id)::int AS \"workspaceCount\",
               count(DISTINCT log.user_id)::int AS \"userCount\", min(account.created_at) AS \"addedAt\",
               (SELECT coalesce(json_agg(json_build_object(
                    'email', email, 'displayName', nullif(display_name, '')) ORDER BY email), '[]')
                FROM (SELECT DISTINCT email, display_name FROM ", $table, " other
                      JOIN users owner ON owner.id = other.added_by WHERE ", $one, " = ", $other, ") owner) AS owners,
               (SELECT coalesce(json_agg(json_build_object(
                    'userId', user_id, 'email', email, 'displayName', nullif(display_name, ''),
                    'totalTokens', tokens, 'requestCount', requests, 'models', models)
                    ORDER BY tokens DESC, email), '[]')
                FROM (
                  SELECT user_id, email, display_name, sum(tokens) AS tokens, sum(requests) AS requests,
                    json_agg(json_build_object('model', model, 'totalTokens', tokens, 'requestCount', requests)
                      ORDER BY tokens DESC, model) AS models
                  FROM (
                    SELECT log.user_id, u.email, u.display_name, coalesce(nullif(log.model, ''), '(unknown)') AS model,
                      coalesce(sum(log.total_tokens), 0) AS tokens, count(*) AS requests
                    FROM ", users!(), " JOIN ", $table, " other ON other.id = log.", $reference, "
                    WHERE ", $one, " = ", $other, " AND ", anywhere!(), "
                    GROUP BY 1, 2, 3, 4) model
                  GROUP BY 1, 2, 3) person) AS users, ",
            tokens!(), ", ", cost!(), ", count(log.id)::int AS \"requestCount\"
             FROM ", $table, " account JOIN workspaces w ON w.id = account.workspace_id
             LEFT JOIN ai_usage_log log ON log.", $reference, " = account.id AND ", anywhere!(),
            " GROUP BY ", $same, " ORDER BY \"totalTokens\" DESC, ", $same
        )
    };
}

of_platform! {
    // What each used it with: an account, a provider of their own, or neither.
    platform_users: concat!(
        "WITH used AS (
           SELECT log.user_id, log.total_tokens, coalesce(nullif(log.model, ''), '(unknown)') AS model,
             account.github_login, account.label AS account_label, provider.provider_type::text, provider.label,
             CASE WHEN log.copilot_account_id IS NOT NULL THEN 'copilot'
               WHEN log.byok_provider_id IS NOT NULL THEN 'provider' ELSE 'direct' END AS kind,
             CASE WHEN log.copilot_account_id IS NOT NULL THEN json_build_array(account.github_login)::text
               ELSE json_build_array(provider.provider_type, provider.label)::text END AS same,
             owner.email, nullif(owner.display_name, '') AS display_name
           FROM ai_usage_log log
           LEFT JOIN github_copilot_accounts account ON account.id = log.copilot_account_id
           LEFT JOIN ai_providers provider ON provider.id = log.byok_provider_id
           LEFT JOIN users owner ON owner.id = coalesce(account.added_by, provider.added_by)
           WHERE ", anywhere!(), "
         ), models AS (
           SELECT user_id, kind, same, model, coalesce(sum(total_tokens), 0) AS tokens, count(*) AS requests,
             min(github_login) AS github_login, min(account_label) AS account_label,
             min(provider_type) AS provider_type, min(label) AS label, min(email) AS email,
             (array_agg(display_name ORDER BY email))[1] AS display_name
           FROM used GROUP BY 1, 2, 3, 4
         ), sources AS (
           SELECT user_id, sum(tokens) AS tokens, json_build_object(
             'kind', kind,
             'label', CASE kind
                 WHEN 'copilot' THEN coalesce(nullif(min(account_label), ''), nullif(min(github_login), ''), 'Copilot')
                 WHEN 'provider' THEN coalesce(nullif(min(label), ''), min(provider_type), 'Provider')
                 ELSE 'Direct (no account)' END,
             'githubLogin', nullif(min(github_login), ''),
             'providerType', min(provider_type),
             'ownerEmail', min(email),
             'ownerDisplayName', (array_agg(display_name ORDER BY email))[1],
             'totalTokens', sum(tokens),
             'requestCount', sum(requests),
             'models', json_agg(json_build_object('model', model, 'totalTokens', tokens, 'requestCount', requests)
               ORDER BY tokens DESC, model)) AS source
           FROM models GROUP BY user_id, kind, same
         )
         SELECT ", person!(), ", log.workspace_id AS \"workspaceId\", w.name AS \"workspaceName\", ",
        tokens!(), ", ", parts!(), ", ", cost!(), ", ", requests!(), ", max(log.created_at) AS \"lastUsedAt\",
           (SELECT json_agg(source ORDER BY tokens DESC, source ->> 'label') FROM sources
            WHERE sources.user_id = log.user_id) AS sources
         FROM ", users!(), " JOIN workspaces w ON w.id = log.workspace_id WHERE ", anywhere!(),
        " GROUP BY log.user_id, u.email, u.display_name, log.workspace_id, w.name
          ORDER BY \"totalTokens\" DESC, email, w.name LIMIT $3"
    );
    platform_copilot_accounts: accounts!(
        "github_copilot_accounts", "copilot_account_id",
        "account.github_login AS \"githubLogin\", max(account.label) AS label",
        "account.github_login", "other.github_login", "account.github_login"
    );
    platform_providers: accounts!(
        "ai_providers", "byok_provider_id",
        "account.provider_type::text AS \"providerType\", account.label",
        "account.provider_type, account.label",
        "(other.provider_type, other.label)", "(account.provider_type, account.label)"
    );
    platform_models: concat!(
        "SELECT log.model, nullif(log.provider, '') AS provider, ", tokens!(), ", ", cost!(), ", ", requests!(), ",
           count(DISTINCT log.user_id)::int AS \"userCount\",
           (SELECT json_agg(json_build_object(
                'userId', user_id, 'email', email, 'displayName', nullif(display_name, ''),
                'workspaceName', name, 'totalTokens', tokens, 'requestCount', requests)
                ORDER BY tokens DESC, email, name)
            FROM (
              SELECT used.user_id, u.email, u.display_name, w.name, coalesce(sum(used.total_tokens), 0) AS tokens,
                count(*) AS requests
              FROM ai_usage_log used JOIN users u ON u.id = used.user_id JOIN workspaces w ON w.id = used.workspace_id
              WHERE used.model = log.model AND used.created_at >= $1 AND used.created_at <= $2
              GROUP BY 1, 2, 3, 4) person) AS users
         FROM ai_usage_log log WHERE log.model IS NOT NULL AND ", anywhere!(),
        " GROUP BY log.model, log.provider ORDER BY \"totalTokens\" DESC, model, provider"
    );
}

/// All that was used in a workspace, by mode and by project.
pub async fn by_mode(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): Path<String>,
    Query(asked): Asked,
) -> Answer {
    check_member(&app, &workspace, user).await?;
    let period = asked.get("period").map(|period| period.to_lowercase());
    let (period, since) = match period.as_deref() {
        Some("today") => ("today", "today"),
        Some("7d") => ("7d", "7 days"),
        Some("all") => ("all", "all"),
        _ => ("30d", "30 days"),
    };
    macro_rules! since {
        () => {
            "log.workspace_id = $1 AND log.created_at >= CASE $2
               WHEN 'all' THEN '-infinity' WHEN 'today' THEN date_trunc('day', now(), 'UTC')
               WHEN '7 days' THEN now() - interval '7 days' ELSE now() - interval '30 days' END"
        };
    }
    const MODES: &str = concat!(
        "SELECT coalesce(log.mode, 'unknown') AS mode, ", parts!(), ", ", tokens!(), ", ", requests!(), ",
           coalesce(sum(log.estimated_cost_usd), 0)::float8 AS \"costUsd\"
         FROM ai_usage_log log WHERE ", since!(), " GROUP BY 1 ORDER BY 1"
    );
    const PROJECTS: &str = concat!(
        "SELECT log.project_id AS \"projectId\", ", requests!(), ", ", tokens!(), " FROM ai_usage_log log
         WHERE ", since!(), " GROUP BY log.project_id ORDER BY count(*) DESC, log.project_id LIMIT 25"
    );
    let modes = app.db.all(MODES, params![&workspace, since]).await?;
    let projects = app.db.all(PROJECTS, params![&workspace, since]).await?;
    let total = |name: &str| crate::db::plain(modes.iter().filter_map(|mode| mode[name].as_f64()).sum::<f64>().into());
    let totals =
        json!({ "tokens": total("totalTokens"), "requests": total("requestCount"), "costUsd": total("costUsd") });
    let mut by_mode = json!({});
    for mut mode in modes {
        if let Value::String(name) = mode["mode"].take() {
            mode.as_object_mut().map(|mode| mode.remove("mode"));
            by_mode[name] = mode;
        }
    }
    let usage = json!({ "period": period, "totals": totals, "byMode": by_mode, "perProject": projects });
    answer(200, json!({ "data": usage }))
}

#[cfg(test)]
mod tests {
    use super::{date, iso};

    #[test]
    fn dates_are_read_like_javascript_does() {
        for (text, read) in [
            ("2026-01-02", Some("2026-01-02T00:00:00.000Z")),
            ("2026-01-02T03:04", Some("2026-01-02T03:04:00.000Z")),
            ("2026-01-02T03:04:05.678", Some("2026-01-02T03:04:05.678Z")),
            ("2026-01-02T03:04:05+07:00", Some("2026-01-01T20:04:05.000Z")),
            ("yesterday", None),
            ("", None),
        ] {
            assert_eq!(date(text).map(iso).as_deref(), read, "{text}");
        }
    }
}
