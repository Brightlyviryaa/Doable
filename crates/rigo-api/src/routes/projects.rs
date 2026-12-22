//! Projects: finding, making, changing and deleting them, and who may.

use std::{collections::HashMap, env::var, sync::LazyLock, time::Duration};

use axum::extract::{Path, Query, State};
use chrono::Utc;
use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

use super::{check_project, community::{copy_files, execute}, frameworks, slug, whole_number};
use crate::{
    Shared, db,
    http::{Answer, Failure, Json, User, answer, data, fail, refuse},
    limits::{DELETE_TIMEOUT, REMIX_TIMEOUT},
    pictures,
    params,
    published::Site,
    plans::limits,
    turn,
    zod::{self, Rule, Schema, object, one_of, text, uuid},
};

type One = Path<String>;
type Asked = Query<HashMap<String, String>>;

const MISSING: &str = "Project not found";

fn name(message: Option<&'static str>) -> Schema {
    let kept = text().rule(Rule::Min(1, message));
    Schema::Then(text().min(1).max(100).into(), zod::without_tags, kept.into())
}

fn is_slug(slug: &str) -> bool {
    let inside = |c: char| matches!(c, 'a'..='z' | '0'..='9' | '-');
    !slug.is_empty() && slug.chars().all(inside) && !slug.starts_with('-') && !slug.ends_with('-')
}

static CREATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("name", name(Some("Name cannot be empty after sanitization"))),
        ("slug", text().min(3).max(50).rule(Rule::Pattern(is_slug, "Invalid")).optional()),
        ("description", text().max(500).optional()),
        ("templateId", uuid().optional()),
        ("folderId", uuid().optional()),
        ("workspaceId", uuid().optional()),
        ("prompt", text().max(5000).optional()),
        ("frameworkId", text().max(50).optional()),
    ])
});

static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("name", name(None).optional()),
        ("description", text().max(500).optional()),
        ("status", one_of(&["creating", "draft", "published", "error"]).optional()),
        ("visibility", one_of(&["public", "private"]).optional()),
        ("folderId", uuid().nullish()),
    ])
});

static MOVE: LazyLock<Schema> = LazyLock::new(|| object([("folderId", uuid().nullable())]));

static ADD: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("email", text().rule(Rule::Pattern(zod::is_email, "Invalid email"))),
        ("role", one_of(&["owner", "admin", "editor", "viewer"]).default("editor")),
    ])
});

static SETTINGS: LazyLock<Schema> = LazyLock::new(|| {
    let most = Schema::Number { whole: true, min: Some(0.0), max: Some(10_000.0) };
    object([("rateLimitPerMinute", most.nullable())])
});

/// A project, and what somebody is in it.
pub struct Found {
    pub project: Value,
    /// Of the workspace, or else of the project.
    pub role: String,
    pub member: Option<String>,
}

impl Found {
    pub fn workspace(&self) -> &str {
        self.project["workspace_id"].as_str().unwrap_or_default()
    }

    pub fn can_edit(&self) -> bool {
        matches!(&*self.role, "owner" | "admin" | "member" | "editor")
    }

    pub fn can_manage(&self) -> bool {
        matches!(&*self.role, "owner" | "admin")
    }
}

/// The database has another word for "private".
fn show(mut project: Value) -> Value {
    if project["visibility"] == "restricted" {
        project["visibility"] = "private".into();
    }
    project
}

/// A project that the user may not see looks like one that does not exist.
/// Whoever opens one that is shared by link joins it.
pub async fn find(app: &Shared, id: &str, user: Uuid) -> Result<Found, Failure> {
    let id = check_project(id)?;
    const QUERY: &str = "
        SELECT p.*, m.role AS \"asMember\",
          coalesce(m.role::text, c.role::text, CASE WHEN u.is_platform_admin THEN 'owner' END) AS \"asAny\"
        FROM projects p JOIN users u ON u.id = $2
        LEFT JOIN workspace_members m ON m.workspace_id = p.workspace_id AND m.user_id = u.id
        LEFT JOIN project_collaborators c ON c.project_id = p.id AND c.user_id = u.id
        WHERE p.id = $1 AND p.deleted_at IS NULL";
    let Some(Value::Object(mut project)) = app.db.one(QUERY, params![id, user]).await? else {
        return fail(404, MISSING);
    };
    let mut take = |name: &str| project.shift_remove(name).and_then(|role| role.as_str().map(str::to_owned));
    let (member, role) = (take("asMember"), take("asAny"));
    let role = match role {
        Some(role) => role,
        None if project["visibility"] == "public" => {
            const JOIN: &str = "
                INSERT INTO project_collaborators (project_id, user_id, role) VALUES ($1, $2, 'editor')
                ON CONFLICT DO NOTHING";
            app.db.all(JOIN, params![id, user]).await?;
            "editor".into()
        }
        None => return fail(404, MISSING),
    };
    Ok(Found { project: show(project.into()), role, member })
}

/// The id of a list or a folder in the address, if there is one.
fn asked_id<'a>(asked: &'a HashMap<String, String>, name: &str) -> Result<Option<&'a str>, Failure> {
    match asked.get(name).filter(|id| !id.is_empty()) {
        Some(id) if !zod::is_uuid(id) => fail(400, &format!("Invalid {name}")),
        id => Ok(id.map(String::as_str)),
    }
}

/// The number of a page and its size.
fn asked_page(asked: &HashMap<String, String>) -> (i64, i64) {
    let number = |name: &str, usual| asked.get(name).and_then(|text| whole_number(text)).unwrap_or(usual);
    (number("page", 1).clamp(1, i32::MAX.into()), number("pageSize", 20).clamp(1, 100))
}

fn list(rows: Vec<Value>, total: Option<&Value>, (page, size): (i64, i64)) -> Answer {
    let total = total.and_then(|row| row["total"].as_i64()).unwrap_or(0);
    let pagination = json!({ "total": total, "page": page, "pageSize": size, "totalPages": (total + size - 1) / size });
    let rows: Vec<_> = rows.into_iter().map(show).collect();
    answer(200, json!({ "data": rows, "pagination": pagination }))
}

/// The workspace that is asked about, or the one of the user that changed last.
async fn workspace(app: &Shared, asked: Option<&str>, user: Uuid) -> Result<Option<String>, Failure> {
    const QUERY: &str = "
        SELECT w.id FROM workspaces w JOIN workspace_members m ON m.workspace_id = w.id
        WHERE m.user_id = $1 AND ($2::uuid IS NULL OR w.id = $2) ORDER BY w.updated_at DESC LIMIT 1";
    let found = app.db.one(QUERY, params![user, asked]).await?;
    Ok(found.and_then(|workspace| workspace["id"].as_str().map(str::to_owned)))
}

pub async fn all(State(app): State<Shared>, User(user): User, Query(asked): Asked) -> Answer {
    let (wanted, folder) = (asked_id(&asked, "workspaceId")?, asked_id(&asked, "folderId")?);
    let page = asked_page(&asked);
    let Some(workspace) = workspace(&app, wanted, user).await? else {
        return match wanted {
            Some(_) => fail(403, "Access denied to this workspace"),
            None => list(Vec::new(), None, (1, page.1)),
        };
    };
    let given = |name: &str| asked.get(name).map(String::as_str).filter(|text| !text.is_empty());
    let status = given("status");
    if status.is_some_and(|status| !["creating", "draft", "published", "error"].contains(&status)) {
        return fail(400, "Invalid status filter");
    }
    macro_rules! wanted {
        () => {
            " FROM projects p WHERE workspace_id = $1 AND deleted_at IS NULL AND ($2::text IS NULL OR status::text = $2)
              AND ($3::uuid IS NULL OR folder_id = $3)
              AND ($4::text IS NULL OR name ILIKE '%' || $4 || '%' OR description ILIKE '%' || $4 || '%')"
        };
    }
    const TOTAL: &str = concat!("SELECT count(*)::int AS total", wanted!());
    const PAGE: &str = concat!(
        "SELECT *, EXISTS (SELECT 1 FROM project_stars WHERE project_id = p.id AND user_id = $5) AS starred",
        wanted!(),
        " ORDER BY updated_at DESC, id LIMIT $6 OFFSET $7"
    );
    let search = given("search");
    let total = app.db.one(TOTAL, params![&workspace, status, folder, search]).await?;
    let values = params![&workspace, status, folder, search, user, page.1, (page.0 - 1) * page.1];
    list(app.db.all(PAGE, values).await?, total.as_ref(), page)
}

pub async fn starred(State(app): State<Shared>, User(user): User) -> Answer {
    const QUERY: &str = "
        SELECT p.*, true AS starred FROM project_stars s JOIN projects p ON p.id = s.project_id
        WHERE s.user_id = $1 AND p.deleted_at IS NULL AND (
          EXISTS (SELECT 1 FROM workspace_members m WHERE m.workspace_id = p.workspace_id AND m.user_id = $1)
          OR EXISTS (SELECT 1 FROM project_collaborators c WHERE c.project_id = p.id AND c.user_id = $1))
        ORDER BY s.created_at DESC";
    data(app.db.all(QUERY, params![user]).await?.into_iter().map(show).collect::<Vec<_>>())
}

/// Projects of other workspaces: the user was added, or opened a link that
/// still works.
pub async fn shared(State(app): State<Shared>, User(user): User, Query(asked): Asked) -> Answer {
    macro_rules! shared {
        () => {
            " FROM projects p
              LEFT JOIN share_link_visits v ON v.project_id = p.id AND v.visitor_user_id = $1
              LEFT JOIN project_collaborators c ON c.project_id = p.id AND c.user_id = $1
              WHERE p.deleted_at IS NULL AND (c.id IS NOT NULL OR (v.id IS NOT NULL AND p.visibility = 'public'))
                AND NOT EXISTS (
                  SELECT 1 FROM workspace_members m WHERE m.workspace_id = p.workspace_id AND m.user_id = $1)"
        };
    }
    const TOTAL: &str = concat!("SELECT count(*)::int AS total", shared!());
    const PAGE: &str = concat!(
        "SELECT p.*, EXISTS (SELECT 1 FROM project_stars WHERE project_id = p.id AND user_id = $1) AS starred",
        shared!(),
        " ORDER BY greatest(v.last_visited_at, c.added_at, p.updated_at) DESC, p.id LIMIT $2 OFFSET $3"
    );
    let page = asked_page(&asked);
    let total = app.db.one(TOTAL, params![user]).await?;
    let rows = app.db.all(PAGE, params![user, page.1, (page.0 - 1) * page.1]).await?;
    list(rows, total.as_ref(), page)
}

pub async fn viewed(State(app): State<Shared>, User(user): User, Query(asked): Asked) -> Answer {
    let wanted = asked_id(&asked, "workspaceId")?;
    let page = asked_page(&asked);
    let Some(workspace) = workspace(&app, wanted, user).await? else {
        return list(Vec::new(), None, (1, page.1));
    };
    macro_rules! viewed {
        () => {
            " FROM project_views v JOIN projects p ON p.id = v.project_id
              WHERE v.user_id = $1 AND p.workspace_id = $2 AND p.deleted_at IS NULL"
        };
    }
    const TOTAL: &str = concat!("SELECT count(*)::int AS total", viewed!());
    const PAGE: &str = concat!(
        "SELECT p.*, v.viewed_at,
           EXISTS (SELECT 1 FROM project_stars WHERE project_id = p.id AND user_id = $1) AS starred",
        viewed!(),
        " ORDER BY v.viewed_at DESC LIMIT $3 OFFSET $4"
    );
    let total = app.db.one(TOTAL, params![user, &workspace]).await?;
    let rows = app.db.all(PAGE, params![user, &workspace, page.1, (page.0 - 1) * page.1]).await?;
    list(rows, total.as_ref(), page)
}

/// The framework that a wish names, unless it names both.
fn framework_in(prompt: &str) -> Option<&'static str> {
    static NEXT: LazyLock<Regex> = LazyLock::new(|| {
        let names = r"(?i)\b(next\.?js|next\s*1[3-9]|app\s+router|server\s+actions?|server\s+components?)\b";
        Regex::new(names).expect("a pattern")
    });
    static VITE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bvite\b").expect("a pattern"));
    match (NEXT.is_match(prompt), VITE.is_match(prompt)) {
        (true, false) => Some("nextjs-app"),
        (false, true) => Some("vite-react"),
        _ => None,
    }
}

async fn check_folder(app: &Shared, folder: Option<&str>, workspace: &str) -> Result<(), Failure> {
    let Some(folder) = folder else { return Ok(()) };
    const QUERY: &str = "SELECT id FROM folders WHERE id = $1 AND workspace_id = $2";
    match app.db.one(QUERY, params![folder, workspace]).await? {
        Some(_) => Ok(()),
        None => fail(400, "folderId must belong to the same workspace"),
    }
}

/// Of at least 3 and at most 50 letters.
fn unused(slug: &str) -> String {
    let time = format!("{:x}", Utc::now().timestamp_millis());
    format!("{}-{time}", &slug[..slug.len().min(38)])
}

pub async fn create(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let mut body = body.value()?;
    if let Value::Object(fields) = &mut body {
        // Names that older clients use.
        for (name, others) in [
            ("workspaceId", &["workspace_id"][..]),
            ("templateId", &["template_id"]),
            ("folderId", &["folder_id"]),
            ("frameworkId", &["framework_id", "framework"]),
        ] {
            let names = [&[name][..], others].concat();
            let given = names.iter().find_map(|name| fields.get(*name).filter(|value| !value.is_null()).cloned());
            match given {
                Some(value) => fields.insert(name.into(), value),
                None => fields.shift_remove(name),
            };
        }
    }
    let body = CREATE.parse(&body).or_else(|issues| {
        refuse(400, json!({ "error": "Validation failed", "details": zod::by_field(&issues) }))
    })?;
    let field = |name: &str| body[name].as_str();
    // Never a guess, which would put it in the wrong one.
    let Some(workspace) = field("workspaceId") else { return fail(400, "workspaceId is required") };
    if app.db.member(workspace, user).await?.is_none_or(|role| role == "viewer") {
        return fail(403, "Access denied — requires member role or higher");
    }

    const ABOUT: &str = "
        SELECT w.plan::text AS plan, coalesce(w.max_projects_override, l.max_projects) AS most,
          (SELECT count(*)::int FROM projects WHERE workspace_id = w.id AND deleted_at IS NULL) AS projects,
          (SELECT default_framework_id FROM workspace_ai_settings WHERE workspace_id = w.id) AS framework
        FROM workspaces w LEFT JOIN platform_plan_limits l ON l.plan = w.plan::text WHERE w.id = $1";
    let about = app.db.one(ABOUT, params![workspace]).await?.unwrap_or_default();
    let framework = field("frameworkId")
        .filter(|id| !id.is_empty())
        .or_else(|| framework_in(field("prompt")?))
        .or_else(|| about["framework"].as_str().filter(|id| !id.is_empty()));
    if let Some(framework) = framework {
        let enabled = frameworks::enabled(&app).await?;
        if !enabled.iter().any(|name| name == framework) {
            let error = format!("Invalid framework \"{framework}\". Allowed: {}", enabled.join(", "));
            return refuse(400, json!({ "error": "Validation failed", "details": { "framework": [error] } }));
        }
    }
    let plan = about["plan"].as_str().unwrap_or_default();
    let most = about["most"].as_i64().or(limits(plan).projects);
    if let Some(most) = most.filter(|most| about["projects"].as_i64().unwrap_or(0) >= *most) {
        return fail(403, &format!("Project limit reached ({most} for {plan} plan). Upgrade to create more."));
    }
    check_folder(&app, field("folderId"), workspace).await?;

    let name = field("name").unwrap_or_default();
    let mut slug = field("slug").map_or_else(|| slug(name), str::to_owned);
    if slug.len() < 3 {
        slug = unused(&slug);
    }
    const INSERT: &str = "
        INSERT INTO projects (workspace_id, name, slug, description, template_id, folder_id, framework_id)
        VALUES ($1, $2, $3, $4, $5, $6, coalesce($7, 'vite-react')) RETURNING *";
    let insert = async |slug: &str| {
        let rest = [field("description"), field("templateId"), field("folderId"), framework];
        app.db.one(INSERT, params![workspace, name, slug, rest[0], rest[1], rest[2], rest[3]]).await
    };
    let project = match insert(&slug).await {
        Err(error) if db::is_duplicate(&error) => insert(&unused(&slug)).await?,
        project => project?,
    };
    answer(201, json!({ "data": project.map(show) }))
}

pub async fn read(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let mut found = find(&app, &id, user).await?;
    const QUERY: &str = "SELECT 1 AS starred FROM project_stars WHERE user_id = $1 AND project_id = $2";
    found.project["starred"] = app.db.one(QUERY, params![user, &id]).await?.is_some().into();
    data(found.project)
}

async fn save(app: &Shared, found: Found, id: &str, body: &Value) -> Answer {
    let folder = body.get("folderId");
    check_folder(app, folder.and_then(Value::as_str), found.workspace()).await?;
    if body.as_object().is_none_or(Map::is_empty) {
        return data(found.project);
    }
    const QUERY: &str = "
        UPDATE projects SET name = coalesce($2, name), description = coalesce($3, description),
          status = coalesce($4, status), visibility = coalesce($5, visibility),
          folder_id = CASE WHEN $6 THEN $7::uuid ELSE folder_id END
        WHERE id = $1 AND deleted_at IS NULL RETURNING *";
    let field = |name: &str| body[name].as_str();
    let visibility = field("visibility").map(|name| if name == "private" { "restricted" } else { name });
    let to = folder.and_then(Value::as_str);
    let values = params![id, field("name"), field("description"), field("status"), visibility, folder.is_some(), to];
    match app.db.one(QUERY, values).await? {
        Some(project) => data(show(project)),
        None => fail(404, MISSING),
    }
}

pub async fn update(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let found = find(&app, &id, user).await?;
    if !found.can_edit() {
        return fail(403, "Viewers cannot edit projects");
    }
    save(&app, found, &id, &body.fields(&UPDATE)?).await
}

pub async fn move_to(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let found = find(&app, &id, user).await?;
    if !found.can_edit() {
        return fail(403, "Viewers cannot edit projects");
    }
    save(&app, found, &id, &body.fields(&MOVE)?).await
}

pub async fn delete(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let found = find(&app, &id, user).await?;
    if !found.can_manage() {
        return fail(403, "Only workspace owners and admins can delete projects");
    }
    let project = check_project(&id)?;
    // Sums of the usage stay, without the project. There is one for each day
    // or month, user, service and model, so they are added to one there is.
    macro_rules! merge {
        ($table:literal, $time:literal) => {
            concat!(
                "WITH merged AS (UPDATE ", $table, " kept SET
                   request_count = kept.request_count + gone.request_count,
                   total_prompt_tokens = kept.total_prompt_tokens + gone.total_prompt_tokens,
                   total_completion_tokens = kept.total_completion_tokens + gone.total_completion_tokens,
                   total_thinking_tokens = kept.total_thinking_tokens + gone.total_thinking_tokens,
                   total_tokens = kept.total_tokens + gone.total_tokens,
                   total_cost_usd = kept.total_cost_usd + gone.total_cost_usd,
                   total_credits = kept.total_credits + gone.total_credits,
                   total_duration_ms = kept.total_duration_ms + gone.total_duration_ms,
                   tool_call_count = kept.tool_call_count + gone.tool_call_count
                 FROM ", $table, " gone
                 WHERE gone.project_id = $1 AND kept.project_id IS NULL AND kept.", $time, " = gone.", $time, "
                   AND kept.user_id = gone.user_id AND kept.workspace_id = gone.workspace_id
                   AND kept.provider = gone.provider AND kept.model = gone.model
                 RETURNING gone.id)
                 DELETE FROM ", $table, " WHERE id IN (SELECT id FROM merged)"
            )
        };
    }
    let site = Site::find(&app, project).await?;
    turn::forget(&app, project).await;
    app.previews.forget(project).await;
    pictures::forget(&app, project).await;
    let work = async {
        let mut client = app.db.pool().get().await?;
        let work = client.transaction().await?;
        execute(&work, merge!("ai_usage_daily", "date"), params![project]).await?;
        execute(&work, merge!("ai_usage_monthly", "month"), params![project]).await?;
        if execute(&work, "DELETE FROM projects WHERE id = $1", params![project]).await? == 0 {
            return fail(404, MISSING);
        }
        // Node removes its picture.
        execute(&work, "SELECT pg_notify('project_deleted', $1)", params![project]).await?;
        Ok(work.commit().await?)
    };
    timeout(DELETE_TIMEOUT, work).await??;

    let folder = app.projects.join(project.to_string());
    tokio::spawn(async move {
        app.ai.engines.evict(&project.to_string()).await;
        // Its server says in its folder which process it is.
        if let Some(site) = site {
            site.take_down(&app).await;
        }
        // The second time for what its server still wrote.
        for wait in [0, 10] {
            sleep(Duration::from_secs(wait)).await;
            if let Err(error) = tokio::fs::remove_dir_all(&folder).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!("cannot remove the files of project {project}: {error}");
            }
        }
    });
    data(json!({ "id": id, "deleted": true }))
}

async fn set_status(app: &Shared, id: &str, user: Uuid, status: &str, refusal: &str) -> Answer {
    if !find(app, id, user).await?.can_manage() {
        return fail(403, refusal);
    }
    const QUERY: &str = "
        UPDATE projects SET status = $2, updated_at = now() WHERE id = $1 AND deleted_at IS NULL
        RETURNING id, status";
    match app.db.one(QUERY, params![id, status]).await? {
        Some(project) => data(project),
        None => fail(404, MISSING),
    }
}

pub async fn archive(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    set_status(&app, &id, user, "archived", "Only workspace owners and admins can archive projects").await
}

pub async fn unarchive(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    set_status(&app, &id, user, "draft", "Only workspace owners and admins can unarchive projects").await
}

/// With its files, but without secrets and history.
pub async fn duplicate(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let found = find(&app, &id, user).await?;
    if !found.can_edit() {
        return fail(403, "Viewers cannot duplicate projects");
    }
    let source = check_project(&id)?;
    let work = async {
        let mut client = app.db.pool().get().await?;
        let work = client.transaction().await?;
        let copy = Uuid::new_v4();
        const CREATE: &str = "
            INSERT INTO projects (id, workspace_id, name, slug, description, template_id, folder_id, framework_id)
            SELECT $2, workspace_id, name || ' (Copy)', $3, description, template_id, folder_id, framework_id
            FROM projects WHERE id = $1";
        let slug = unused(&format!("{:.33}-copy", found.project["slug"].as_str().unwrap_or_default()));
        execute(&work, CREATE, params![source, copy, slug]).await?;
        copy_files(&work, &app.projects.join(source.to_string()), source, copy).await?;
        work.commit().await?;
        Ok::<_, Failure>(copy)
    };
    let copy = timeout(REMIX_TIMEOUT, work).await??;
    let project = app.db.one("SELECT * FROM projects WHERE id = $1", params![copy]).await?;
    answer(201, json!({ "data": project.map(show) }))
}

pub async fn star(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    find(&app, &id, user).await?;
    const REMOVE: &str = "DELETE FROM project_stars WHERE user_id = $1 AND project_id = $2 RETURNING project_id";
    const ADD: &str = "INSERT INTO project_stars (user_id, project_id) VALUES ($1, $2) ON CONFLICT DO NOTHING";
    let starred = app.db.one(REMOVE, params![user, &id]).await?.is_none();
    if starred {
        app.db.all(ADD, params![user, &id]).await?;
    }
    data(json!({ "projectId": id, "starred": starred }))
}

pub async fn view(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let found = find(&app, &id, user).await?;
    const VIEW: &str = "
        INSERT INTO project_views (user_id, project_id, viewed_at) VALUES ($1, $2, now())
        ON CONFLICT (user_id, project_id) DO UPDATE SET viewed_at = now()";
    app.db.all(VIEW, params![user, &id]).await?;
    if found.member.is_none() && found.project["visibility"] == "public" {
        const VISIT: &str = "
            INSERT INTO share_link_visits (project_id, visitor_user_id) VALUES ($1, $2)
            ON CONFLICT (project_id, visitor_user_id) DO UPDATE SET
              visit_count = share_link_visits.visit_count + 1, last_visited_at = now()";
        app.db.all(VISIT, params![&id, user]).await?;
    }
    answer(200, json!({ "ok": true }))
}

pub async fn visitors(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let project = check_project(&id)?;
    const FIND: &str = "
        SELECT m.role FROM projects p
        LEFT JOIN workspace_members m ON m.workspace_id = p.workspace_id AND m.user_id = $2
        WHERE p.id = $1 AND p.deleted_at IS NULL";
    match app.db.one(FIND, params![project, user]).await? {
        None => return fail(404, MISSING),
        Some(member) if member["role"].is_null() => return fail(403, "Access denied"),
        Some(_) => {}
    }
    const QUERY: &str = "
        SELECT v.visitor_user_id AS user_id, u.display_name, u.email, v.visit_count, v.first_visited_at, v.last_visited_at
        FROM share_link_visits v JOIN users u ON u.id = v.visitor_user_id
        WHERE v.project_id = $1 ORDER BY v.last_visited_at DESC";
    let visitors = app.db.all(QUERY, params![project]).await?;
    let visits: i64 = visitors.iter().filter_map(|visitor| visitor["visit_count"].as_i64()).sum();
    data(json!({ "uniqueVisitors": visitors.len(), "totalVisits": visits, "visitors": visitors }))
}

pub async fn collaborators(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    find(&app, &id, user).await?;
    const QUERY: &str = "
        SELECT c.user_id, c.role, c.added_at, u.email, u.display_name, u.avatar_url
        FROM project_collaborators c JOIN users u ON u.id = c.user_id
        WHERE c.project_id = $1 ORDER BY c.added_at";
    data(app.db.all(QUERY, params![&id]).await?)
}

pub async fn add_collaborator(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let found = find(&app, &id, user).await?;
    match found.member.as_deref() {
        None => return fail(403, "Only the project owner can add collaborators"),
        Some("viewer") => return fail(403, "Viewers cannot add collaborators"),
        Some(_) => {}
    }
    let Ok(body) = body.value() else { return fail(400, "Invalid JSON body") };
    let body = ADD.parse(&body).or_else(|issues| {
        refuse(400, json!({ "error": "Validation failed", "details": zod::by_field(&issues) }))
    })?;
    // They could delete the project, which a member cannot.
    if ["owner", "admin"].iter().any(|role| body["role"] == *role) && !found.can_manage() {
        return fail(403, "Only workspace owners and admins can add owners and admins");
    }
    const FIND: &str = "
        SELECT u.id, u.email, u.display_name, u.avatar_url, m.role FROM users u
        LEFT JOIN workspace_members m ON m.user_id = u.id AND m.workspace_id = $2 WHERE lower(u.email) = lower($1)";
    let Some(invited) = app.db.one(FIND, params![body["email"].as_str(), found.workspace()]).await? else {
        return fail(404, "User not found");
    };
    if !invited["role"].is_null() {
        return fail(409, "User is already a workspace member with access to this project");
    }
    const ADD_ONE: &str = "
        INSERT INTO project_collaborators (project_id, user_id, role) VALUES ($1, $2, $3)
        ON CONFLICT (project_id, user_id) DO NOTHING RETURNING user_id, role, added_at";
    let values = params![&id, invited["id"].as_str(), body["role"].as_str()];
    let Some(mut added) = app.db.one(ADD_ONE, values).await? else {
        return fail(409, "User is already a collaborator on this project");
    };
    for name in ["email", "display_name", "avatar_url"] {
        added[name] = invited[name].clone();
    }
    answer(201, json!({ "data": added }))
}

pub async fn remove_collaborator(
    State(app): State<Shared>,
    User(user): User,
    Path((id, other)): Path<(String, String)>,
) -> Answer {
    match find(&app, &id, user).await?.member.as_deref() {
        None => return fail(403, "Only the project owner can remove collaborators"),
        Some("viewer") => return fail(403, "Viewers cannot remove collaborators"),
        Some(_) => {}
    }
    const QUERY: &str = "DELETE FROM project_collaborators WHERE project_id = $1 AND user_id = $2 RETURNING user_id";
    if !zod::is_uuid(&other) || app.db.one(QUERY, params![&id, &other]).await?.is_none() {
        return fail(404, "Collaborator not found");
    }
    data(json!({ "removed": true }))
}

pub async fn connector_settings(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let found = find(&app, &id, user).await?;
    let limit = &found.project["connector_settings"]["rateLimitPerMinute"];
    data(json!({ "rateLimitPerMinute": limit.as_i64() }))
}

pub async fn set_connector_settings(
    State(app): State<Shared>,
    User(user): User,
    Path(id): One,
    body: Json,
) -> Answer {
    if !find(&app, &id, user).await?.can_edit() {
        return fail(403, "Insufficient permissions");
    }
    let Ok(body) = body.value() else { return fail(400, "Invalid JSON") };
    let body = SETTINGS.parse(&body).or_else(|issues| {
        refuse(400, json!({ "error": "Invalid settings", "details": issues }))
    })?;
    const QUERY: &str = "UPDATE projects SET connector_settings = $2, updated_at = now() WHERE id = $1";
    app.db.all(QUERY, params![&id, db::json(&body)]).await?;
    data(body)
}

/// Lets what runs in a preview use the connectors and the database of its
/// project for 15 minutes.
async fn token(app: &Shared, id: &str, user: Uuid) -> Answer {
    const SECONDS: i64 = 15 * 60;
    let found = find(app, id, user).await?;
    let claims = json!({
        "projectId": found.project["id"], "workspaceId": found.workspace(), "userId": user.to_string(),
        "kind": "connector-proxy",
    });
    let Value::Object(claims) = claims else { return fail(500, "Internal server error") };
    let token = app.project_tokens.sign(claims, SECONDS).map_err(|error| error.to_string())?;
    answer(200, json!({ "token": token, "expiresIn": SECONDS }))
}

pub async fn connector_token(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    token(&app, &id, user).await
}

pub async fn data_token(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    if var("DOABLE_APP_DB_ENABLED").is_ok_and(|value| value == "0") {
        return fail(404, "Not found");
    }
    token(&app, &id, user).await
}

#[cfg(test)]
mod tests {
    use super::{framework_in, is_slug, unused};

    #[test]
    fn a_wish_can_name_a_framework() {
        for (prompt, framework) in [
            ("a Next.js blog", Some("nextjs-app")),
            ("nextjs", Some("nextjs-app")),
            ("use NEXT 15", Some("nextjs-app")),
            ("with server  components", Some("nextjs-app")),
            ("Vite + React shop", Some("vite-react")),
            ("Next.js or Vite, you choose", None),
            ("the next 12 days", None),
            ("invite friends, react to posts", None),
        ] {
            assert_eq!(framework_in(prompt), framework, "{prompt}");
        }
    }

    #[test]
    fn slugs_of_projects() {
        assert!(is_slug("a-b1") && is_slug("a"));
        assert!(!is_slug("-a") && !is_slug("a-") && !is_slug("A") && !is_slug("a b") && !is_slug(""));
        assert!(is_slug(&unused("project")) && unused(&"a".repeat(50)).len() == 50);
    }
}
