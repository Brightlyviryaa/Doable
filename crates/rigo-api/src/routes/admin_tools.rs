//! For admins of the platform: which tools the AI may use in each mode.

use std::sync::LazyLock;

use axum::extract::{Path, State};
use serde_json::{Value, json};

use crate::{
    Shared,
    db::array,
    http::{Answer, Json, PlatformAdmin, answer, fail},
    params,
    zod::{Schema, list, object, text},
};

static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    object([("allowedTools", list(text().max(100)).max(200)), ("description", text().max(500).nullish())])
});

const TOOLS: [(&str, &str, &str); 18] = [
    ("create_file", "doable", "Create a new file with content"),
    ("edit_file", "doable", "Replace entire file content"),
    ("read_file", "doable", "Read full file contents"),
    ("list_files", "doable", "List all files in project"),
    ("install_package", "doable", "Run npm install for packages"),
    ("deploy_preview", "doable", "Deploy to preview URL"),
    ("ask_clarification", "doable", "Ask user clarifying questions"),
    ("create_plan", "doable", "Create step-by-step plan"),
    ("mark_step_complete", "doable", "Mark a plan step as completed"),
    ("provision_supabase", "doable", "Provision Supabase project"),
    ("request_integration", "doable", "Request third-party integration"),
    ("search_files", "doable", "Search for files by pattern"),
    ("view", "sdk", "SDK: View file contents"),
    ("grep", "sdk", "SDK: Search file contents"),
    ("glob", "sdk", "SDK: Find files by glob pattern"),
    ("ask_user", "sdk", "SDK: Ask user a question"),
    ("report_intent", "sdk", "SDK: Report planned action"),
    ("bash", "sdk", "SDK: Execute shell commands"),
];
const EDIT: (&str, &str, &str) = ("edit", "sdk", "SDK: Edit file (built-in)");
const PLANNING: [&str; 3] = ["ask_clarification", "create_plan", "mark_step_complete"];

fn tools() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    TOOLS.into_iter().chain([EDIT])
}

/// What the chat goes by when nothing was chosen, the same as in
/// `routes/chat/session-manager.ts`.
fn usual() -> [Value; 2] {
    let agent: Vec<_> = tools().map(|tool| tool.0).filter(|name| !PLANNING.contains(name)).collect();
    let plan: Vec<_> = ["read_file", "list_files", "search_files"].into_iter().chain(PLANNING).collect();
    let mode = |mode: &str, tools: Vec<&str>, description: &str| {
        json!({
            "mode": mode,
            "allowed_tools": tools,
            "description": description,
            "updated_by": null,
            "updated_at": "1970-01-01T00:00:00.000Z",
            "is_default": true,
        })
    };
    [
        mode("agent", agent, "Build mode — full file creation, editing, install, and deploy tools."),
        mode("plan", plan, "Strategize / plan mode — read-only analysis tools plus plan creation."),
    ]
}

pub async fn list_modes(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    const QUERY: &str = "SELECT *, false AS is_default FROM mode_tool_config ORDER BY mode";
    let mut modes = app.db.all(QUERY, &[]).await?;
    for mode in usual() {
        if !modes.iter().any(|other| other["mode"] == mode["mode"]) {
            modes.push(mode);
        }
    }
    let known: Vec<_> = tools()
        .map(|(name, category, description)| json!({ "name": name, "category": category, "description": description }))
        .collect();
    answer(200, json!({ "modes": modes, "knownTools": known }))
}

pub async fn read_mode(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(mode): Path<String>) -> Answer {
    match app.db.one("SELECT * FROM mode_tool_config WHERE mode = $1", params![&mode]).await? {
        Some(mode) => answer(200, mode),
        None => fail(404, "Mode not found"),
    }
}

fn is_mode(name: &str) -> bool {
    name.len() <= 50
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
}

pub async fn set_mode(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    Path(mode): Path<String>,
    body: Json,
) -> Answer {
    if !is_mode(&mode) {
        return fail(400, "Invalid mode name");
    }
    let body = body.flat(&UPDATE)?;
    let tools: Vec<_> = body["allowedTools"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    const QUERY: &str = "
        INSERT INTO mode_tool_config (mode, allowed_tools, description, updated_by, updated_at)
        VALUES ($1, $2, $3, $4, now())
        ON CONFLICT (mode) DO UPDATE SET allowed_tools = excluded.allowed_tools,
          description = excluded.description, updated_by = excluded.updated_by, updated_at = now()
        RETURNING *";
    let config = app.db.one(QUERY, params![&mode, array(&tools), body["description"].as_str(), me]).await?;
    answer(200, json!({ "ok": true, "config": config }))
}

pub async fn remove_mode(
    State(app): State<Shared>,
    PlatformAdmin(_): PlatformAdmin,
    Path(mode): Path<String>,
) -> Answer {
    match app.db.one("DELETE FROM mode_tool_config WHERE mode = $1 RETURNING mode", params![&mode]).await? {
        Some(_) => answer(200, json!({ "ok": true })),
        None => fail(404, "Mode not found"),
    }
}
