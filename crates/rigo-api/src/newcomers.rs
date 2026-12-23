//! What someone new gets: a workspace, with the apps and the AI that come with
//! it. The first one also gets the platform.

use std::{env, path::PathBuf};

use aws_lc_rs::digest::{SHA256, digest};
use chrono::{DateTime, Utc};
use rigo_common::{auth::secret_matches, db::Error};
use serde_json::{Map, Value, json};
use uuid::{Builder, Uuid};

use crate::{
    App, Shared,
    audit::{self, Client, Target},
    db::json,
    http::Failure,
    params,
    plans::limits,
    routes::{copy_ai, save_defaults, slug_or},
    social::setting,
};

/// An app that every workspace has.
pub struct Builtin {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    command: String,
    args: Vec<String>,
    /// Without it, the app does not work.
    file: PathBuf,
}

/// A program with builtin apps, usually next to this one.
fn program(name: &str, setting: &str) -> PathBuf {
    let given = env::var_os(setting).map(PathBuf::from);
    let here = || env::current_exe().ok().map(|file| file.with_file_name(name));
    let found = given.or_else(here).filter(|file| file.exists());
    found.unwrap_or_else(|| PathBuf::from("/usr/local/bin").join(name))
}

/// The names are also in `turn/connected.rs` and `turn/told.rs`. An id is never
/// used again for something else. `notebooks` is the address of the server that
/// has the cookies of everyone.
pub fn builtins(program: PathBuf, notebook: PathBuf, notebooks: &str) -> Vec<Builtin> {
    let ours = |id, name, app: &str, description| Builtin {
        id,
        name,
        description,
        command: program.to_string_lossy().into_owned(),
        args: vec![app.to_owned()],
        file: program.clone(),
    };
    vec![
        ours(
            "presentation-builder@1", "Presentation Builder", "presentation",
            "Built-in MCP App. Creates editable PowerPoint (.pptx) decks from a topic via an interactive picker. \
             Standards-compliant MCP App (mcpui.dev) — see crates/rigo-mcp.",
        ),
        ours(
            "spreadsheet-builder@1", "Spreadsheet Builder", "spreadsheet",
            "Built-in MCP App. Creates editable Excel (.xlsx) workbooks plus CSV exports from a topic, with formulas, \
             formatting, and a live in-chat table preview. Standards-compliant MCP App (mcpui.dev) — see \
             crates/rigo-mcp.",
        ),
        ours(
            "markdown-builder@1", "Markdown Builder", "markdown",
            "Built-in MCP App. Creates polished Markdown documents with frontmatter, tables, and a live rendered HTML \
             preview, plus .md and .html downloads. Standards-compliant MCP App (mcpui.dev) — see crates/rigo-mcp.",
        ),
        ours(
            "pdf-builder@1", "PDF Builder", "pdf",
            "Built-in MCP App. Creates print-ready PDF documents from a topic by generating a single-file HTML and \
             rendering it via headless Chrome. Returns .pdf and .html downloads with a live preview. \
             Standards-compliant MCP App (mcpui.dev) — see crates/rigo-mcp.",
        ),
        Builtin {
            id: "notebooklm@1",
            name: "NotebookLM",
            description: "Built-in MCP App. Summarizes YouTube videos, answers questions about notebook content, lists \
                sources, and generates visual infographics — all powered by Google NotebookLM. Requires the NotebookLM \
                Chrome extension to be installed and synced. See crates/rigo-notebooks for setup instructions.",
            command: notebook.to_string_lossy().into_owned(),
            args: vec!["--stdio".into(), notebooks.to_owned()],
            file: notebook,
        },
    ]
}

pub fn builtins_from_env(notebooks: &str) -> Vec<Builtin> {
    builtins(program("rigo-mcp", "RIGO_MCP_BIN"), program("rigo-notebooks", "RIGO_NOTEBOOKS_BIN"), notebooks)
}

/// Adds the builtin apps that a workspace, or any, does not have. They cannot be
/// removed for good.
pub async fn add_builtins(app: &App, workspace: Option<&str>) -> Result<(), Error> {
    const QUERY: &str = "
        WITH wanted AS (SELECT id, owner_id FROM workspaces WHERE $1::uuid IS NULL OR id = $1),
        added AS (
          INSERT INTO mcp_connectors (workspace_id, created_by, scope, name, description, transport_type,
            server_command, server_args, auth_type, status)
          SELECT id, owner_id, 'workspace', $3::text, $4, 'stdio', $5, $6, 'none', 'active' FROM wanted
          WHERE NOT EXISTS (
            SELECT FROM mcp_connectors known WHERE known.workspace_id = wanted.id AND scope = 'workspace' AND name = $3::text)
        )
        INSERT INTO workspace_builtin_provisioned (workspace_id, builtin_id) SELECT id, $2 FROM wanted
        ON CONFLICT DO NOTHING";
    for builtin in app.builtins.iter().filter(|builtin| builtin.file.exists()) {
        let args = json(&json!(builtin.args));
        let values = params![workspace, builtin.id, builtin.name, builtin.description, builtin.command.as_str(), args];
        app.db.all(QUERY, values).await?;
    }
    Ok(())
}

/// Points connectors at the program: those saved while these apps were JavaScript
/// files, which are gone, and those saved with another path to it.
async fn move_builtins(app: &App) -> Result<(), Error> {
    const QUERY: &str = "
        UPDATE mcp_connectors SET server_command = $1, server_args = jsonb_build_array($2::text), updated_at = now()
        WHERE transport_type = 'stdio' AND (server_args::text LIKE '%mcp-servers/' || $3 || '/index.mjs%'
          OR server_command LIKE '%/rigo-mcp' AND server_command <> $1 AND server_args = jsonb_build_array($2::text))";
    const NOTEBOOKS: &str = "
        UPDATE mcp_connectors SET server_command = $1, server_args = $2, updated_at = now()
        WHERE transport_type = 'stdio' AND (server_args::text LIKE '%notebooklm/server/dist/server.js%'
          OR server_command LIKE '%/rigo-notebooks' AND (server_command <> $1 OR server_args <> $2::jsonb))";
    let of = |id: &str| app.builtins.iter().find(|builtin| builtin.id == id && builtin.file.exists());
    if let Some(notebooks) = of("notebooklm@1") {
        app.db.all(NOTEBOOKS, params![notebooks.command.as_str(), json(&json!(notebooks.args))]).await?;
    }
    let Some(program) = of("presentation-builder@1") else { return Ok(()) };
    for (name, folder) in [
        ("presentation", "presentation-builder"),
        ("markdown", "markdown-builder"),
        ("spreadsheet", "spreadsheet-builder"),
        ("pdf", "pdf-builder"),
        ("image", "image-generator"),
    ] {
        app.db.all(QUERY, params![program.command.as_str(), name, folder]).await?;
    }
    Ok(())
}

/// Once, at the start.
pub async fn check_builtins(app: Shared) {
    for builtin in app.builtins.iter().filter(|builtin| !builtin.file.exists()) {
        tracing::warn!("{} is not offered: there is no {}", builtin.name, builtin.file.display());
    }
    let result = async {
        move_builtins(&app).await?;
        add_builtins(&app, None).await
    };
    if let Err(error) = result.await {
        tracing::error!("the builtin apps were not checked: {error:#}");
    }
}

/// What a workspace starts with.
#[derive(Clone, Copy)]
pub struct Start<'a> {
    /// Usually a new one.
    pub id: Uuid,
    pub name: &'a str,
    pub slug: &'a str,
    pub description: Option<&'a str>,
    pub plan: &'a str,
}

/// Makes a workspace, or `None` when its slug or its id is taken.
pub async fn create_workspace(app: &Shared, owner: &str, start: Start<'_>) -> Result<Option<Value>, Failure> {
    const QUERY: &str = "
        WITH workspace AS (
          INSERT INTO workspaces (id, name, slug, description, owner_id, plan)
          VALUES ($8, $2, $3, $4, $1::uuid, $5::text::workspace_plan) ON CONFLICT DO NOTHING RETURNING *
        ), member AS (
          INSERT INTO workspace_members (workspace_id, user_id, role) SELECT id, $1::uuid, 'owner' FROM workspace
        ), balance AS (
          INSERT INTO credit_balances (user_id, workspace_id, daily_credits, monthly_credits, rollover_credits,
            plan_type, daily_reset_at, monthly_reset_at)
          SELECT $1::uuid, id, $6::int4, $7::int4, 0, $5, now() + interval '1 day', now() + interval '1 month'
          FROM workspace
        ), settings AS (
          INSERT INTO workspace_ai_settings (workspace_id, show_model_selector) SELECT id, false FROM workspace
        )
        SELECT * FROM workspace";
    let [daily, monthly] = limits(start.plan).credits();
    let values =
        params![owner, start.name, start.slug, start.description, start.plan, daily, monthly, start.id];
    let Some(workspace) = app.db.one(QUERY, values).await? else { return Ok(None) };
    let id = workspace["id"].as_str().unwrap_or_default();
    // It can be used without these.
    if let Err(error) = add_builtins(app, Some(id)).await {
        tracing::error!("a new workspace has no builtin apps: {error:#}");
    }
    if let Err(Failure::Internal(error)) = give_ai(app, id, owner, start.plan).await {
        tracing::error!("a new workspace has no AI: {error}");
    }
    Ok(Some(workspace))
}

/// Everyone has a workspace: those in none get one of their own.
pub async fn ensure_workspace(app: &Shared, user: &Value) -> Result<(), Failure> {
    let id = user["id"].as_str().unwrap_or_default();
    const QUERY: &str = "SELECT workspace_id FROM workspace_members WHERE user_id = $1 LIMIT 1";
    if app.db.one(QUERY, params![id]).await?.is_some() {
        return Ok(());
    }
    let email = user["email"].as_str().unwrap_or_default();
    let name = user["display_name"].as_str().filter(|name| !name.is_empty());
    let name = name.unwrap_or_else(|| email.split('@').next().unwrap_or("user"));
    let slug = slug_or(name, 40, "workspace");
    let mut seed = [0; 16];
    seed.copy_from_slice(&digest(&SHA256, format!("the first workspace of {id}").as_bytes()).as_ref()[..16]);
    let mut start = Start {
        // The same for two requests at once, of which one makes it.
        id: Builder::from_random_bytes(seed).into_uuid(),
        name: &format!("{name}'s workspace"),
        slug: &slug,
        description: None,
        plan: "free",
    };
    if create_workspace(app, id, start).await?.is_none() {
        let slug = format!("{slug}-{}", &Uuid::new_v4().simple().to_string()[..8]);
        start.slug = &slug;
        create_workspace(app, id, start).await?;
    }
    Ok(())
}

/// Copies the AI that is set for a plan into a workspace, and makes it the usual
/// one there.
pub(crate) async fn give_ai(app: &Shared, workspace: &str, owner: &str, plan: &str) -> Result<(), Failure> {
    const QUERY: &str = "
        SELECT source, copilot_account_id, copilot_model, provider_id, provider_model FROM platform_ai_defaults
        WHERE plan = $1";
    let Some(Value::Object(mut choice)) = app.db.one(QUERY, params![plan]).await? else { return Ok(()) };
    if choice["copilot_account_id"].is_null() && choice["provider_id"].is_null() {
        if choice["source"] != "custom" || choice["provider_model"].is_null() {
            return Ok(());
        }
        // The environment named a key before there was a workspace to keep it in.
        let Some(provider) = provider_of_setup(app, workspace, owner, plan, &choice["provider_model"]).await? else {
            return Ok(());
        };
        choice.insert("provider_id".into(), provider);
    }
    let owner: Uuid = owner.parse()?;
    let choice = copy_ai(app, owner, workspace, &choice).await?;
    let mut defaults = Map::new();
    for (name, value) in choice {
        defaults.insert(format!("suggestion_{name}"), value.clone());
        defaults.insert(format!("default_{name}"), value);
    }
    save_defaults(app, workspace, owner, defaults).await?;
    Ok(())
}

/// Makes a provider with the key that the setup saved, for all of a plan.
async fn provider_of_setup(
    app: &Shared,
    workspace: &str,
    owner: &str,
    plan: &str,
    model: &Value,
) -> Result<Option<Value>, Failure> {
    let Some(key) = setting(app, "setup.ai_provider_key").await? else { return Ok(None) };
    let key = app.vault.unseal(&key)?;
    let kind = setting(app, "setup.ai_provider").await?;
    let (kind, usual) = match kind.as_deref() {
        Some("anthropic") => ("anthropic", "https://api.anthropic.com"),
        _ => ("openai", "https://api.openai.com/v1"),
    };
    let url = setting(app, "setup.ai_provider_base_url").await?;
    const QUERY: &str = "
        WITH known AS (
          SELECT id FROM ai_providers WHERE workspace_id = $1 AND base_url = $4 AND is_valid AND scope = 'workspace'
            AND role <> 'embedding'
          ORDER BY created_at LIMIT 1
        ), added AS (
          INSERT INTO ai_providers (workspace_id, label, provider_type, base_url, encrypted_api_key, is_valid, added_by,
            scope)
          SELECT $1, $2, $3::text::ai_provider_type, $4, pgp_sym_encrypt($5, $6), true, $7, 'workspace'
          WHERE NOT EXISTS (SELECT FROM known) RETURNING id
        ), saved AS (
          UPDATE platform_ai_defaults SET provider_id = added.id FROM added WHERE plan = $8 AND provider_id IS NULL
        )
        SELECT id FROM known UNION ALL SELECT id FROM added";
    let values = params![
        workspace, model.as_str(), kind, url.as_deref().unwrap_or(usual), key, app.ai.passphrase.as_str(), owner, plan,
    ];
    Ok(app.db.one(QUERY, values).await?.map(|added| added["id"].clone()))
}

/// Makes someone the owner of the platform: the first one to come, or who has the
/// token that the installation showed. It happens once. `new` is whether they
/// signed up just now.
pub async fn appoint(app: &Shared, user: Uuid, new: bool, token: Option<&str>, client: &Client) -> Result<(), Failure> {
    let mut has_token = false;
    if let (Some(given), Some((right, until))) = (token, &app.auth.install) {
        let until: Option<DateTime<Utc>> = match until {
            Some(until) => Some(*until),
            None => setting(app, "bootstrap_token_expires_at").await?.and_then(|time| time.parse().ok()),
        };
        // Without an end, it is never good.
        has_token = secret_matches(Some(given.as_bytes()), right) && until.is_some_and(|until| Utc::now() <= until);
    }
    // Credits follow the plan, by a trigger. The key of the row that says it is
    // done lets only one through. Of two who are first at the same time, it is the
    // one who was a little earlier.
    const QUERY: &str = "
        WITH chosen AS (
          SELECT id FROM users me WHERE id = $1 AND ($2 OR NOT EXISTS (
            SELECT FROM users other WHERE other.id <> me.id AND (NOT $3 OR (other.created_at, other.id) < (me.created_at, me.id))))
        ), done AS (
          INSERT INTO platform_config AS known (key, value, updated_at) SELECT 'bootstrap_completed_at', to_jsonb($4::text), now() FROM chosen
          ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()
            WHERE known.value IN ('null', 'false', '\"\"', '\"null\"')
          RETURNING key
        ), workspaces AS (
          UPDATE workspaces SET plan = 'enterprise', updated_at = now() FROM done, workspace_members member
          WHERE member.workspace_id = workspaces.id AND member.user_id = $1 AND member.role = 'owner'
        )
        UPDATE users SET is_platform_admin = true, platform_role = 'owner', is_verified_publisher = true,
          updated_at = now()
        FROM done WHERE id = $1 RETURNING id";
    let now = crate::db::iso(Utc::now());
    if app.db.one(QUERY, params![user, has_token, new, now]).await?.is_some() {
        let reason = if has_token { "bootstrap_token" } else { "first_user" };
        audit::record(app, user, client, "bootstrap_promote_owner", Target::User(user), &json!({ "reason": reason })).await;
    }
    Ok(())
}

/// Welcomes someone who may come in. Whatever goes wrong here does not keep them
/// out.
pub async fn welcome(app: &Shared, user: &Value, new: bool, token: Option<&str>, client: &Client) {
    let result = async {
        ensure_workspace(app, user).await?;
        appoint(app, user["id"].as_str().unwrap_or_default().parse()?, new, token, client).await
    };
    if let Err(Failure::Internal(error)) = result.await {
        tracing::error!("someone signed in, but not everything is ready for them: {error}");
    }
}
