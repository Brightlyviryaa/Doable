//! The frameworks new projects can use, which admins of the platform choose.

use std::{env::var, sync::LazyLock};

use axum::extract::State;
use serde_json::{Value, json};

use crate::{
    Shared,
    db::json,
    http::{Answer, Failure, Json, PlatformAdmin, User, answer, fail, refuse},
    params,
    zod::{Schema, list, object, text},
};

static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    object([("enabledFrameworks", list(text())), ("defaultFramework", text().optional())])
});

/// Id, name, description and category.
const FRAMEWORKS: [[&str; 4]; 2] = [
    ["vite-react", "React (Vite)", "Client-side SPA", "Frontend"],
    ["nextjs-app", "Next.js", "Full-stack React", "Full-Stack"],
];
const USUAL: &str = "vite-react";

/// Older versions saved JSON in a JSON string.
fn unwrap(value: &Value) -> Value {
    let inner = value.as_str().and_then(|text| serde_json::from_str(text).ok());
    inner.unwrap_or_else(|| value.clone())
}

struct Choice {
    enabled: Vec<String>,
    usual: String,
}

async fn choice(app: &Shared) -> Result<Choice, Failure> {
    const QUERY: &str = "
        SELECT (SELECT value FROM platform_config WHERE key = 'enabled_frameworks') AS enabled,
          (SELECT value FROM platform_config WHERE key = 'default_framework') AS usual";
    let row = app.db.one(QUERY, &[]).await?.unwrap_or_default();
    let enabled = match unwrap(&row["enabled"]) {
        Value::Array(names) => names.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        _ => {
            let names = var("DOABLE_ENABLED_FRAMEWORKS").unwrap_or_else(|_| USUAL.into());
            names.split(',').map(|name| name.trim().to_owned()).collect()
        }
    };
    Ok(Choice { enabled, usual: unwrap(&row["usual"]).as_str().unwrap_or(USUAL).to_owned() })
}

/// Which frameworks new projects can use.
pub async fn enabled(app: &Shared) -> Result<Vec<String>, Failure> {
    Ok(choice(app).await?.enabled)
}

fn describe([id, name, description, category]: [&str; 4], usual: &str) -> Value {
    json!({ "id": id, "name": name, "description": description, "category": category, "isDefault": id == usual })
}

/// For the dialog that makes a project.
pub async fn available(State(app): State<Shared>, User(_): User) -> Answer {
    let Choice { enabled, usual } = choice(&app).await?;
    let frameworks: Vec<_> = FRAMEWORKS
        .into_iter()
        .filter(|[id, ..]| enabled.iter().any(|name| name == id))
        .map(|framework| describe(framework, &usual))
        .collect();
    answer(200, json!({ "frameworks": frameworks, "defaultFramework": usual }))
}

pub async fn list_all(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let Choice { enabled, usual } = choice(&app).await?;
    let frameworks: Vec<_> = FRAMEWORKS
        .into_iter()
        .map(|framework| {
            let mut described = describe(framework, &usual);
            described["enabled"] = enabled.iter().any(|name| name == framework[0]).into();
            described
        })
        .collect();
    answer(200, json!({ "frameworks": frameworks, "defaultFramework": usual }))
}

// Node reads them again every minute, so a change takes that long.
pub async fn update(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, body: Json) -> Answer {
    let body = body.flat(&UPDATE)?;
    let names: Vec<_> = body["enabledFrameworks"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let Some(first) = names.first() else {
        let reason = json!({ "enabledFrameworks": ["At least one framework must be enabled"] });
        return refuse(400, json!({ "error": { "formErrors": [], "fieldErrors": reason } }));
    };
    let unknown: Vec<_> =
        names.iter().filter(|name| !FRAMEWORKS.iter().any(|[id, ..]| id == *name)).copied().collect();
    if !unknown.is_empty() {
        return fail(400, &format!("Invalid framework IDs: {}", unknown.join(", ")));
    }
    let usual = body["defaultFramework"].as_str().filter(|name| names.contains(name)).unwrap_or(first);
    const QUERY: &str = "
        INSERT INTO platform_config (key, value, updated_at, updated_by)
        VALUES ('enabled_frameworks', $1, now(), $3), ('default_framework', $2, now(), $3)
        ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = now(), updated_by = excluded.updated_by";
    app.db.all(QUERY, params![json(&json!(names)), json(&usual.into()), me]).await?;
    answer(200, json!({ "ok": true, "enabledFrameworks": names, "defaultFramework": usual }))
}
