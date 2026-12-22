//! For admins of the platform: what each plan allows.

use std::sync::LazyLock;

use axum::extract::{Path, State};
use serde_json::{Value, json};

use crate::{
    Shared,
    http::{Answer, Json, PlatformAdmin, answer, fail, refuse},
    params,
    plans::{PLANS, limits},
    zod::{Bool, Schema, flatten, object},
};

static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    let whole = |min, max| Schema::Number { whole: true, min: Some(min), max: Some(max) }.nullish();
    object([
        ("maxProjects", whole(1.0, 100_000.0)),
        ("maxMembers", whole(1.0, 100_000.0)),
        ("dailyCredits", whole(0.0, 1_000_000.0)),
        ("monthlyCredits", whole(0.0, 10_000_000.0)),
        // From 1 MB to 1 GB.
        ("maxFileSize", whole(1_048_576.0, 1_073_741_824.0)),
        ("customDomains", Bool.nullish()),
        ("analytics", Bool.nullish()),
        ("prioritySupport", Bool.nullish()),
    ])
});

pub(super) fn usual(plan: &str) -> Value {
    let limits = limits(plan);
    json!({
        "maxProjects": limits.projects,
        "maxMembers": limits.members,
        "dailyCredits": limits.daily_credits,
        "monthlyCredits": limits.monthly_credits,
        "maxFileSize": limits.file_size,
        "customDomains": limits.domains,
        "analytics": limits.analytics,
        "prioritySupport": limits.support,
    })
}

pub async fn list(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    const QUERY: &str = "
        SELECT plan, updated_at AS \"updatedAt\", max_projects AS \"maxProjects\", max_members AS \"maxMembers\",
          daily_credits AS \"dailyCredits\", monthly_credits AS \"monthlyCredits\",
          max_file_size::float8 AS \"maxFileSize\", custom_domains AS \"customDomains\", analytics,
          priority_support AS \"prioritySupport\"
        FROM platform_plan_limits";
    let rows = app.db.all(QUERY, &[]).await?;
    let plans: Vec<_> = PLANS
        .iter()
        .map(|plan| {
            let row = rows.iter().find(|row| row["plan"] == *plan);
            let mut limits = usual(plan);
            let mut changed = false;
            for (name, limit) in limits.as_object_mut().into_iter().flatten() {
                if let Some(row) = row.filter(|row| !row[name].is_null()) {
                    *limit = row[name].clone();
                    changed = true;
                }
            }
            limits["plan"] = (*plan).into();
            limits["isOverridden"] = changed.into();
            limits["updatedAt"] = row.map(|row| row["updatedAt"].clone()).unwrap_or_default();
            limits
        })
        .collect();
    let defaults: Value = PLANS.iter().map(|plan| ((*plan).to_owned(), usual(plan))).collect();
    answer(200, json!({ "data": plans, "defaults": defaults }))
}

// Node keeps the limits it checks for a minute, so a change takes that long.
pub async fn update(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(plan): Path<String>,
    body: Json,
) -> Answer {
    if !PLANS.contains(&plan.as_str()) {
        return fail(400, "Invalid plan");
    }
    let body = UPDATE.parse(&body.value()?).or_else(|issues| {
        refuse(400, json!({ "error": "Invalid payload", "details": flatten(&issues) }))
    })?;
    const QUERY: &str = "
        INSERT INTO platform_plan_limits (plan, max_projects, max_members, daily_credits, monthly_credits,
          max_file_size, custom_domains, analytics, priority_support, updated_by, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now())
        ON CONFLICT (plan) DO UPDATE SET max_projects = $2, max_members = $3, daily_credits = $4,
          monthly_credits = $5, max_file_size = $6, custom_domains = $7, analytics = $8, priority_support = $9,
          updated_by = $10, updated_at = now()";
    let [projects, members, daily, monthly, size] =
        ["maxProjects", "maxMembers", "dailyCredits", "monthlyCredits", "maxFileSize"].map(|name| body[name].as_i64());
    let [domains, analytics, support] =
        ["customDomains", "analytics", "prioritySupport"].map(|name| body[name].as_bool());
    let values = params![&plan, projects, members, daily, monthly, size, domains, analytics, support, me];
    app.db.all(QUERY, values).await?;
    answer(200, json!({ "ok": true }))
}

pub async fn reset(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(plan): Path<String>) -> Answer {
    if !PLANS.contains(&plan.as_str()) {
        return fail(400, "Invalid plan");
    }
    const QUERY: &str = "
        UPDATE platform_plan_limits SET max_projects = NULL, max_members = NULL, daily_credits = NULL,
          monthly_credits = NULL, max_file_size = NULL, custom_domains = NULL, analytics = NULL,
          priority_support = NULL, updated_at = now()
        WHERE plan = $1";
    app.db.all(QUERY, params![&plan]).await?;
    answer(200, json!({ "ok": true }))
}
