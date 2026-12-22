//! What the AI can do itself: write and read files, add packages, make plans, and
//! ask for services. `doing.json` says how it is told about it.

use std::{path::PathBuf, sync::{Arc, LazyLock, Weak}};

use regex::Regex;
use serde_json::{Value, json};
use tokio::{sync::Mutex, task::spawn_blocking};
use uuid::Uuid;

use super::guards::{Place, with_colors};
use crate::{
    App, Shared, files,
    http::{Failure, fail},
    integrations,
    limits::{INSTALL_TIMEOUT, MAX_FILE, MAX_PACKAGES, MAX_QUESTIONS, TOOL_TIMEOUT},
    params,
    routes::{previews, project_files::{checked, shown}},
    run::run_with,
    supabase,
};

static KNOWN: LazyLock<Vec<Value>> =
    LazyLock::new(|| serde_json::from_str(include_str!("doing.json")).expect("it is part of the program"));

pub struct Doing {
    app: Weak<App>,
    place: Place,
    root: PathBuf,
    /// `/app` is what programs in the sandbox see as the project, and the AI says
    /// that here too. Projects of Next.js do have such a folder.
    has_app: bool,
    /// npm does not work twice in one folder.
    installing: Mutex<()>,
}

/// A package at the registry of npm. No addresses, folders or options.
fn is_package(name: &str) -> bool {
    static PACKAGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(@[A-Za-z0-9~][\w.~-]*/)?[A-Za-z0-9~][\w.~-]*(@[\w.^~<>=*+-]+)?$").expect("a constant")
    });
    name.len() <= 214 && PACKAGE.is_match(name)
}

/// Names as one text, or as a list, which some models give.
fn packages(given: &Value) -> Vec<String> {
    match given {
        Value::String(names) => names.split([' ', ',', '\n', '\t']).filter(|name| !name.is_empty()).map(str::to_owned).collect(),
        Value::Array(names) => names.iter().flat_map(packages).collect(),
        _ => Vec::new(),
    }
}

fn text<'a>(given: &'a Value, name: &str) -> Result<&'a str, Failure> {
    given[name].as_str().map_or_else(|| fail(400, &format!("`{name}` must be a text")), Ok)
}

fn plan(project: Uuid, given: &Value) -> Result<(Value, String), Failure> {
    let id = Uuid::new_v4().to_string();
    let (summary, complexity) = (text(given, "summary")?, given["complexity"].as_str().unwrap_or("moderate"));
    let mut page = format!("# Plan\n\nPlan ID: {id}\n\n{summary}\n\n**Complexity:** {complexity}\n\n");
    let mut steps = Vec::new();
    for (at, step) in given["steps"].as_array().into_iter().flatten().enumerate() {
        let title = text(step, "title")?;
        let description = step["description"].as_str().unwrap_or_default();
        page += &format!("## {}. {title}\n\n{description}\n\n", at + 1);
        if let Some(details) = step["details"].as_str().filter(|details| !details.is_empty()) {
            page += &format!("**Details:** {details}\n\n");
        }
        let paths: Vec<_> = step["filePaths"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !paths.is_empty() {
            page += &format!("**Files:** {}\n\n", paths.join(", "));
        }
        let mut step = json!({
            "id": Uuid::new_v4().to_string(), "order": at + 1, "title": title, "description": description,
            "details": step["details"], "filePaths": step["filePaths"], "status": "pending",
        });
        if let Some(step) = step.as_object_mut() {
            step.retain(|_, value| !value.is_null());
        }
        steps.push(step);
    }
    if steps.is_empty() {
        return fail(400, "A plan needs `steps`");
    }
    page += "\n---\nAfter each step, call mark_step_complete(stepId, planId).\n";
    let plan = json!({
        "id": id, "projectId": project.to_string(), "summary": summary, "complexity": complexity, "steps": steps,
        "status": "draft", "createdAt": crate::db::iso(chrono::Utc::now()),
    });
    Ok((plan, page))
}

impl Doing {
    pub async fn new(app: &Shared, place: Place) -> Result<Self, Failure> {
        const QUERY: &str = "SELECT framework_id FROM projects WHERE id = $1";
        let row = app.db.one(QUERY, params![place.project]).await?.unwrap_or_default();
        Ok(Self {
            app: Arc::downgrade(app),
            root: app.projects.join(place.project.to_string()),
            has_app: row["framework_id"].as_str().is_some_and(|id| id != "vite-react"),
            place,
            installing: Mutex::new(()),
        })
    }

    /// What the AI is told that it can do.
    pub async fn listed(&self, app: &App) -> Result<Vec<Value>, Failure> {
        const QUERY: &str = "
            SELECT 1 AS one FROM integration_connections
            WHERE workspace_id = $1 AND integration_id = $2 AND status = 'active' AND (user_id = $3 OR scope = 'workspace')
            LIMIT 1";
        let values = params![&self.place.workspace, supabase::ACCOUNT, self.place.user];
        let migrates = app.db.one(QUERY, values).await?.is_some();
        Ok(KNOWN.iter().filter(|tool| migrates || tool["name"] != "run_supabase_migration").cloned().collect())
    }

    pub fn has(name: &str) -> bool {
        KNOWN.iter().any(|tool| tool["name"] == name)
    }

    /// Within the project, however the AI calls it.
    fn name<'a>(&self, given: &'a str) -> &'a str {
        let root = self.root.to_str().unwrap_or_default();
        let name = given.strip_prefix(root).filter(|rest| rest.is_empty() || rest.starts_with('/')).unwrap_or(given);
        let name = name.strip_prefix("./").or(name.strip_prefix('/')).unwrap_or(name);
        if self.has_app { name } else { name.strip_prefix("app/").filter(|rest| !rest.is_empty()).unwrap_or(name) }
    }

    /// What it did, or why it did not.
    pub async fn run(&self, tool: &str, given: &Value) -> Value {
        let done = match self.app.upgrade() {
            Some(app) => self.go(&app, tool, given).await,
            None => fail(503, "The server is stopping"),
        };
        done.unwrap_or_else(|failure| json!({ "success": false, "error": failure.reason() }))
    }

    async fn go(&self, app: &Shared, tool: &str, given: &Value) -> Result<Value, Failure> {
        match tool {
            "create_file" | "edit_file" => self.write(app, tool == "create_file", given).await,
            "read_file" => self.read(given).await,
            "list_files" => self.list(given).await,
            // Node still has the programs that keep it apart.
            "bash" => {
                let asked = json!({
                    "project": self.place.project.to_string(), "workspace": self.place.workspace,
                    "user": self.place.user.to_string(), "command": text(given, "command")?,
                });
                let done = app.gateway.ask_for("/internal/bash", &app.internal_secret, &asked, TOOL_TIMEOUT).await;
                done.or_else(|why| fail(502, &why))
            }
            "install_package" => self.install(app, given).await,
            "deploy_preview" => self.address(app).await,
            "ask_clarification" => {
                let questions: Vec<_> = given["questions"].as_array().into_iter().flatten().take(MAX_QUESTIONS).collect();
                if questions.is_empty() {
                    return fail(400, "`questions` must be a list");
                }
                let message = format!("Asked {} clarification questions", questions.len());
                Ok(json!({ "success": true, "questions": questions, "message": message }))
            }
            "create_plan" => {
                let (plan, page) = plan(self.place.project, given)?;
                let root = self.root.clone();
                if let Err(error) = spawn_blocking(move || files::write(&root, ".doable/plan.md", page)).await? {
                    tracing::warn!("a plan of project {} was not written: {error}", self.place.project);
                }
                let message = format!("Created plan with {} steps", plan["steps"].as_array().map_or(0, Vec::len));
                Ok(json!({ "success": true, "plan": plan, "message": message }))
            }
            "provision_supabase" => Ok(json!({
                "success": true, "_sseHint": "provision_supabase_required",
                "reason": "The chat UI should open the Supabase project creation dialog.",
                "name": given["name"].as_str().unwrap_or_default(),
            })),
            "run_supabase_migration" => self.migrate(app, given).await,
            "request_integration" => {
                let id = text(given, "integrationId")?;
                let known = integrations::find(id);
                let name = known.and_then(|one| one["displayName"].as_str()).unwrap_or(id);
                let mut wanted = json!({
                    "success": true, "_sseHint": "integration_required", "integrationId": id, "displayName": name,
                    "reason": given["reason"].as_str().unwrap_or_default(),
                    "message": format!(
                        "✋ STOP THIS TURN NOW. The \"{name}\" Connect popup is now open for the user. \
                         Do NOT call any more tools and do NOT create or edit any files this turn. End \
                         immediately with ONE short sentence telling the user to connect {name} (or \
                         decline). Building resumes AUTOMATICALLY after they act — you will be \
                         re-prompted then. Continuing to build now would be wrong: the credential does \
                         not exist yet."
                    ),
                });
                if let Some(picture) = known.map(|one| &one["logoUrl"]).filter(|picture| picture.is_string()) {
                    wanted["logoUrl"] = picture.clone();
                }
                Ok(wanted)
            }
            "mark_step_complete" => Ok(json!({
                "success": true, "stepId": text(given, "stepId")?, "planId": text(given, "planId")?, "status": "completed",
            })),
            _ => fail(404, &format!("Tool '{tool}' does not exist")),
        }
    }

    async fn write(&self, app: &Shared, new: bool, given: &Value) -> Result<Value, Failure> {
        let name = checked(self.name(text(given, "path")?))?;
        // Some models use the name that other tools have for it.
        let content = given["content"].as_str().or(given["file_text"].as_str());
        let Some(content) = content else { return fail(400, "`content` must be a text") };
        if content.len() > MAX_FILE {
            return fail(400, &format!("{name} is too large"));
        }
        if let Some(reason) = self.place.refuses(app, &name, content).await? {
            return fail(400, &reason);
        }
        let content = with_colors(&name, content.to_owned());
        let (root, wanted, all) = (self.root.clone(), name.clone(), content.clone());
        let written = spawn_blocking(move || {
            let old = root.join(&wanted).symlink_metadata().is_ok();
            files::write(&root, &wanted, all).map(|()| old)
        });
        let old = written.await?.or_else(|error| fail(400, &format!("Cannot write {name}: {error}")))?;
        app.live.write(&self.place.project.to_string(), &name, &content).await;
        let message = match (new, old) {
            (true, true) => format!("Overwrote existing file {name}"),
            (true, false) => format!("Created {name}"),
            _ => format!("Updated {name}"),
        };
        let mut done = json!({ "success": true, "path": name, "size": content.len(), "message": message });
        if new {
            done["overwritten"] = old.into();
        }
        Ok(done)
    }

    async fn read(&self, given: &Value) -> Result<Value, Failure> {
        let name = checked(self.name(text(given, "path")?))?;
        let (root, wanted) = (self.root.clone(), name.clone());
        let found = spawn_blocking(move || {
            let path = files::inside(&root, &wanted).filter(|path| path.is_file());
            let Some(path) = path else { return fail(404, &format!("File not found: {wanted}")) };
            if path.metadata()?.len() > MAX_FILE as u64 {
                return fail(400, &format!("{wanted} is too large"));
            }
            Ok(String::from_utf8_lossy(&std::fs::read(path)?).into_owned())
        });
        let content = found.await??;
        Ok(json!({ "success": true, "path": name, "lines": content.split('\n').count(), "content": content }))
    }

    async fn list(&self, given: &Value) -> Result<Value, Failure> {
        let folder = match self.name(given["directory"].as_str().unwrap_or(".")).trim_end_matches('/') {
            "" | "." => String::new(),
            "app" if !self.has_app => String::new(),
            folder => checked(folder)? + "/",
        };
        let root = self.root.clone();
        let names = spawn_blocking(move || {
            let mut names: Vec<_> = shown(&root).map(|file| file.name).filter(|name| name.starts_with(&folder)).collect();
            names.sort();
            names
        });
        let names = names.await?;
        Ok(json!({ "success": true, "count": names.len(), "files": names }))
    }

    /// The names come from the AI, which may have been told them by a page that it
    /// read. They are not given to a shell, and npm sees no secrets of the server.
    async fn install(&self, app: &Shared, given: &Value) -> Result<Value, Failure> {
        let names = packages(&given["packages"]);
        if names.is_empty() || names.len() > MAX_PACKAGES {
            return fail(400, &format!("`packages` must be 1 to {MAX_PACKAGES} names of packages"));
        }
        if let Some(wrong) = names.iter().find(|name| !is_package(name)) {
            return fail(400, &format!("'{wrong}' is not the name of a package at npm"));
        }
        let dev = given["dev"] == true;
        let registry = std::env::var("NPM_CONFIG_REGISTRY").unwrap_or_else(|_| "https://registry.npmjs.org/".into());
        // `.npmrc` of the project could name another program as git.
        let mut args = vec![
            "install", "--ignore-scripts", "--include=dev", "--legacy-peer-deps", "--no-audit", "--no-fund", "--git=git",
            "--registry", &registry, if dev { "--save-dev" } else { "--save" }, "--",
        ];
        args.extend(names.iter().map(String::as_str));
        let settings = [("NODE_ENV", "development"), ("FORCE_COLOR", "0")];
        let result = {
            let _alone = self.installing.lock().await;
            run_with(&self.root, "npm", &args, &settings, INSTALL_TIMEOUT).await
        };
        let project = self.place.project.to_string();
        let (done, output) = match result {
            Ok(output) => (output.ok, format!("{}{}", String::from_utf8_lossy(&output.out), output.error)),
            Err(error) => (false, error),
        };
        let start = output.char_indices().rev().nth(499).map_or(0, |(at, _)| at);
        let mut message = if done { format!("Installed {}", names.join(", ")) } else { "Install failed".to_owned() };
        if done && previews::address(app, self.place.project).await?.is_some() {
            let again = json!({ "do": "restart", "project": project, "user": self.place.user.to_string() });
            match previews::node(app, again).await {
                Ok(_) => message += " (dev server restarted)",
                Err(error) => tracing::warn!("the server of {project} did not start again: {error}"),
            }
        }
        Ok(json!({ "success": done, "packages": names, "dev": dev, "message": message, "output": output[start..] }))
    }

    async fn address(&self, app: &Shared) -> Result<Value, Failure> {
        if previews::address(app, self.place.project).await?.is_none() {
            return Ok(json!({
                "success": false,
                "message": "Dev server is not running yet — the preview URL isn't available. Wait a few seconds and \
                            retry; do not treat this as a code error to fix.",
            }));
        }
        let url = format!("{}/preview/{}/", app.mail.api.trim_end_matches('/'), self.place.project);
        Ok(json!({ "success": true, "url": url, "message": "Live preview is available." }))
    }

    async fn migrate(&self, app: &Shared, given: &Value) -> Result<Value, Failure> {
        let sql = text(given, "sql")?;
        let Some(token) = supabase::token(app, self.place.user, &self.place.workspace).await? else {
            return fail(400, "No Supabase management token found. User must connect Supabase first.");
        };
        let Some(reference) = self.place.supabase(app).await?.flatten() else {
            return fail(400, "No Supabase project ref found. User must connect a Supabase project first.");
        };
        match supabase::query(app, &token, &reference, sql).await {
            Ok(rows) => Ok(json!({ "success": true, "message": "Migration executed successfully.", "rows": rows })),
            Err(refused) => fail(400, &format!("Migration failed: {}", refused.reason)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_packages_of_the_registry() {
        for name in ["react", "@types/node", "react@^19.0.0", "@a/b@latest", "JSONStream", "lodash.get@>=4", "x@1.0.0-rc.1"] {
            assert!(is_package(name), "{name}");
        }
        for name in [
            "", "-g", "--script-shell=x", "a;id", "$(id)", "../x", "./x", "/x", "a/b", "http://x/y.tgz", "git+ssh://x", "x@npm:y",
            "x@file:../y", "@/x", "a b",
        ] {
            assert!(!is_package(name), "{name}");
        }
        assert_eq!(packages(&json!("a  b,c\n")), ["a", "b", "c"]);
        assert_eq!(packages(&json!(["a", "b c", 1])), ["a", "b", "c"]);
    }

    #[test]
    fn names_are_within_the_project() {
        let mut doing = Doing {
            app: Weak::new(),
            place: Place { project: Uuid::nil(), workspace: String::new(), user: Uuid::nil() },
            root: "/data/p".into(),
            has_app: false,
            installing: Mutex::new(()),
        };
        for (given, name) in [
            ("/data/p/src/a.ts", "src/a.ts"), ("./a", "a"), ("/app/src/a", "src/a"), ("app/a", "a"), ("app", "app"),
            ("/data/people/a", "data/people/a"), ("/data/p", ""),
        ] {
            assert_eq!(doing.name(given), name, "{given}");
        }
        doing.has_app = true;
        assert_eq!(doing.name("/app/page.tsx"), "app/page.tsx");
    }

    #[test]
    fn plans_are_written_down() {
        let given = json!({ "summary": "S", "complexity": "simple", "steps": [
            { "title": "A", "description": "a", "filePaths": ["x", "y"] }, { "title": "B", "description": "b", "details": "d" },
        ] });
        let (made, page) = plan(Uuid::nil(), &given).unwrap();
        assert_eq!((&made["steps"][1]["order"], made["steps"][1].get("filePaths")), (&json!(2), None));
        assert!(page.contains("## 1. A\n\na\n\n**Files:** x, y\n\n## 2. B\n\nb\n\n**Details:** d\n\n\n---\nAfter"), "{page}");
        assert!(plan(Uuid::nil(), &json!({ "summary": "S" })).is_err());
    }
}
