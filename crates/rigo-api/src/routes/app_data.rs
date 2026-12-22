//! What apps do with their database, and what those who make them do with it in
//! the settings.

use std::{env::var, time::Instant};

use axum::{
    extract::{Path, State},
    http::HeaderMap,
};
use serde_json::{Value, json};

use super::{app_accounts::session, projects::find};
use crate::{
    Shared,
    apps::Caller,
    database::{Database, hash, is_migration, is_table, quoted},
    http::{Answer, Failure, Json, User, answer, data, fail, refuse},
    limits::MAX_ARGUMENTS,
    params,
};

type Asked = Json<MAX_ARGUMENTS>;

fn number(name: &str, usual: u64) -> u64 {
    var(name).ok().and_then(|value| value.trim().parse().ok()).unwrap_or(usual)
}

fn deny<T>(status: u16, code: &str, message: &str) -> Result<T, Failure> {
    refuse(status, json!({ "ok": false, "error": { "code": code, "message": message } }))
}

fn invalid<T>(message: &str) -> Result<T, Failure> {
    deny(400, "PARAMS_INVALID", message)
}

/// One request of an app.
struct Work {
    app: Shared,
    caller: Caller,
    what: &'static str,
    statements: String,
    values: Vec<Value>,
    body: Value,
    start: Instant,
}

impl Work {
    async fn begin(
        app: Shared,
        caller: Caller,
        headers: &HeaderMap,
        body: Asked,
        what: &'static str,
    ) -> Result<Self, Failure> {
        let start = Instant::now();
        if !caller.may_use(&format!("data.{what}")) {
            return deny(403, "TOOL_NOT_ALLOWED", &format!("This API key may not call data.{what}"));
        }
        if matches!(what, "exec" | "migrate") && !caller.server {
            let why = "DDL/migration ops require a server-tier API key or the MCP control plane.";
            return deny(403, "TIER_INSUFFICIENT", why);
        }
        if !caller.has_turn(&app) {
            return deny(429, "RATE_LIMITED", "Per-project rate limit exceeded");
        }
        let mut body = body.or_empty().value()?;
        // Other sites cannot send this without asking first.
        if headers.get("x-doable-data-api").is_none_or(|value| value != "1") {
            return invalid("Missing or wrong X-Doable-Data-Api header (expected '1')");
        }
        let statements = body["sql"].as_str().unwrap_or_default().to_owned();
        if what != "schema" {
            if statements.trim().is_empty() {
                return invalid("sql is required");
            }
            let most = number("DOABLE_APP_DB_SQL_MAX_BYTES", 65_536);
            if statements.len() as u64 > most {
                return invalid(&format!("sql exceeds {most} bytes"));
            }
        }
        let values = match body.get_mut("params").map(Value::take) {
            None => Vec::new(),
            Some(Value::Array(values)) => values,
            Some(_) => return invalid("params must be an array"),
        };
        let most = number("DOABLE_APP_DB_PARAM_MAX", 1024);
        if values.len() as u64 > most {
            return invalid(&format!("params length exceeds {most}"));
        }
        if what == "migrate" && !body["migration_id"].as_str().is_some_and(is_migration) {
            return invalid("migration_id is required and must match ^[a-z0-9_-]{1,80}$");
        }
        Ok(Self { app, caller, what, statements, values, body, start })
    }

    fn database(&self) -> Database<'_> {
        Database { app: &self.app, project: self.caller.project }
    }

    fn elapsed(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    async fn note(&self, kind: Option<&str>, status: &str, rows: Option<i64>, error: Option<&str>) {
        const QUERY: &str = "
            INSERT INTO connector_audit (project_id, integration, action, user_id, status, duration_ms, statement_type,
              sql_hash, params_hash, rows_returned, error_code)
            VALUES ($1, 'doable.data', $2, $3, $4, $5::bigint::int, $6, $7, $8, $9::bigint::int, $10)";
        // The same but for its spaces is the same.
        let words = self.statements.split_whitespace().collect::<Vec<_>>().join(" ");
        let words = (!words.is_empty()).then(|| hash(&words));
        let values = (!self.values.is_empty()).then(|| hash(&json!(self.values).to_string()));
        let duration = i64::try_from(self.elapsed()).unwrap_or(0);
        let written = params![
            self.caller.project, format!("data.{}", self.what), self.caller.user, status, duration, kind, words, values,
            rows, error,
        ];
        if let Err(error) = self.app.db.all(QUERY, written).await {
            tracing::warn!("cannot write down what project {} did: {error:#}", self.caller.project);
        }
    }

    /// The answer to what has no rows, and `kind` of statement for the list.
    async fn finish(&self, kind: &str, result: Result<Value, String>) -> Answer {
        match result {
            Ok(mut given) => {
                self.note(Some(kind), "ok", None, None).await;
                given["ok"] = true.into();
                given["elapsed_ms"] = self.elapsed().into();
                answer(200, given)
            }
            Err(why) => self.unavailable(&why).await,
        }
    }

    async fn unavailable(&self, why: &str) -> Answer {
        self.note(None, "error", None, Some("WORKER_UNAVAILABLE")).await;
        deny(503, "WORKER_UNAVAILABLE", why)
    }

    /// Asks for rows, or runs statements.
    async fn run(&self, mut request: Value) -> Answer {
        let limit = |name: &str, usual: u64, most: u64| {
            let wanted = self.body[name].as_f64().filter(|wanted| *wanted > 0.0);
            wanted.map_or(usual, |wanted| (wanted as u64).clamp(1, most))
        };
        let rows = number("DOABLE_APP_DB_ROW_CAP", 10_000);
        let usual = number("DOABLE_APP_DB_QUERY_TIMEOUT_MS", 5_000);
        request["op"] = self.what.into();
        request["sql"] = self.statements.as_str().into();
        request["params"] = json!(self.values);
        request["row_cap"] = limit("row_cap", rows, rows).into();
        request["timeout_ms"] = limit("timeout_ms", usual, number("DOABLE_APP_DB_EXEC_TIMEOUT_MS", 30_000)).into();
        let mut given = match self.database().ask(request).await {
            Ok(given) => given,
            Err(why) => return self.unavailable(&why).await,
        };
        if given["ok"] != true {
            let error = &given["error"];
            let code = error["code"].as_str().unwrap_or("INTERNAL");
            let status = match code {
                "TIMEOUT" => 408,
                "RLS_VIOLATION" => 403,
                "FORBIDDEN_STMT" | "SYNTAX" => 400,
                _ => 503,
            };
            self.note(None, "error", None, Some(code)).await;
            let error = json!({ "code": code, "message": error["message"] });
            return answer(status, json!({ "ok": false, "error": error, "elapsed_ms": self.elapsed() }));
        }
        let count = given["rowCount"].as_i64().unwrap_or(0);
        self.note(None, "ok", (self.what == "query").then_some(count), None).await;
        let mut list = |name: &str| Some(given[name].take()).filter(Value::is_array).unwrap_or_else(|| json!([]));
        let (rows, fields) = (list("rows"), list("fields"));
        answer(200, json!({
            "ok": true, "rows": rows, "rowCount": count, "fields": fields, "truncated": given["truncated"] == true,
            "elapsed_ms": self.elapsed(),
        }))
    }
}

pub async fn query(State(app): State<Shared>, caller: Caller, headers: HeaderMap, body: Asked) -> Answer {
    let work = Work::begin(app, caller, &headers, body, "query").await?;
    let visitor = session(&work.app, work.caller.project, &headers);
    // Those who own the app may see what is of others.
    let all = headers.get("x-doable-admin").is_some_and(|value| value == "1");
    if all && visitor.as_ref().is_none_or(|visitor| visitor["adm"] != true) {
        return deny(403, "ADMIN_REQUIRED", "Admin reads require a signed-in admin account.");
    }
    // Who sees their own rows: the visitor of the app who is signed in, whom a
    // server says it is, or who has the preview open.
    let named = || headers.get("x-doable-app-user").filter(|_| work.caller.server)?.to_str().ok().map(str::to_owned);
    let who = visitor.as_ref().and_then(|visitor| visitor["sub"].as_str().map(str::to_owned)).or_else(named);
    let who = who.unwrap_or_else(|| work.caller.user.map(|user| user.to_string()).unwrap_or_default());
    work.run(json!({ "app_user_id": who, "elevated": all })).await
}

pub async fn exec(State(app): State<Shared>, caller: Caller, headers: HeaderMap, body: Asked) -> Answer {
    Work::begin(app, caller, &headers, body, "exec").await?.run(json!({ "app_user_id": null, "elevated": false })).await
}

pub async fn schema(State(app): State<Shared>, caller: Caller, headers: HeaderMap, body: Asked) -> Answer {
    let work = Work::begin(app, caller, &headers, body, "schema").await?;
    let tables = work.database().tables().await.map(|tables| json!({ "tables": tables }));
    work.finish("SCHEMA", tables).await
}

pub async fn migrate(State(app): State<Shared>, caller: Caller, headers: HeaderMap, body: Asked) -> Answer {
    let work = Work::begin(app, caller, &headers, body, "migrate").await?;
    let name = work.body["migration_id"].as_str().unwrap_or_default();
    let result = work.database().migrate(name, &work.statements).await;
    work.finish("DDL", result).await
}

/// The database of a project, for those who can open it, or only for its admins
/// when `refused` says why others cannot use it.
async fn open<'a>(app: &'a Shared, id: &str, user: uuid::Uuid, refused: Option<&str>) -> Result<Database<'a>, Failure> {
    let found = find(app, id, user).await?;
    if let Some(why) = refused.filter(|_| !found.can_manage()) {
        return fail(403, why);
    }
    Ok(Database { app, project: id.parse()? })
}

/// Says that something did not work, and writes down why.
fn failed<T>(result: Result<T, String>, what: &str) -> Result<T, Failure> {
    result.or_else(|why| {
        tracing::error!("{what}: {why}");
        fail(500, what)
    })
}

pub async fn migrations(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    let database = open(&app, &id, user, None).await?;
    const QUERY: &str = "SELECT migration_id, sql_hash, applied_at FROM _doable_migrations ORDER BY applied_at DESC";
    let rows = match database.rows(QUERY).await {
        // There were none yet.
        Err(why) if why.contains("does not exist") => Vec::new(),
        rows => failed(rows, "Failed to read migrations")?,
    };
    answer(200, json!({ "migrations": rows }))
}

/// The table that a request is about.
fn table(body: &Value) -> Result<&str, Failure> {
    match body["table"].as_str().filter(|name| is_table(name)) {
        Some(name) => Ok(name),
        None => fail(400, "Invalid or protected table name"),
    }
}

pub async fn drop_table(State(app): State<Shared>, User(user): User, Path(id): Path<String>, body: Json) -> Answer {
    let database = open(&app, &id, user, Some("Only an owner or admin can drop tables")).await?;
    let body = body.or_empty().value()?;
    let name = table(&body)?;
    let dropped = database.run(&format!("DROP TABLE IF EXISTS \"{name}\" CASCADE")).await;
    failed(dropped, "Failed to drop table")?;
    answer(200, json!({ "ok": true, "dropped": name }))
}

pub async fn reset(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    let database = open(&app, &id, user, Some("Only an owner or admin can reset the database")).await?;
    let work = async {
        let rows = database.rows("SELECT tablename FROM pg_tables WHERE schemaname = 'public'").await?;
        let tables: Vec<_> = rows.iter().filter_map(|row| row["tablename"].as_str()).map(quoted).collect();
        if !tables.is_empty() {
            database.run(&format!("DROP TABLE IF EXISTS {} CASCADE", tables.join(", "))).await?;
        }
        Ok(tables.len())
    };
    let count = failed(work.await, "Failed to reset database")?;
    answer(200, json!({ "ok": true, "dropped": count }))
}

/// Lets people only see the rows of a table that are their own.
pub async fn protect(State(app): State<Shared>, User(user): User, Path(id): Path<String>, body: Json) -> Answer {
    const FAILED: &str = "Failed to enable row-level security";
    let database = open(&app, &id, user, Some("Only an owner or admin can change row-level security")).await?;
    let body = body.or_empty().value()?;
    let name = table(&body)?;
    let query = format!(
        "SELECT column_name FROM information_schema.columns WHERE table_schema = 'public' AND table_name = '{name}'"
    );
    let columns = failed(database.rows(&query).await, FAILED)?;
    let owners = ["created_by", "owner_id", "user_id"];
    let Some(owner) = owners.into_iter().find(|owner| columns.iter().any(|row| row["column_name"] == *owner)) else {
        let why = "Table has no owner column (created_by / owner_id / user_id) to scope a policy by. Add one first.";
        return fail(400, why);
    };
    let policy = format!("{name}_owner");
    let own = format!("(\"{owner}\"::text = current_setting('app.user_id', true))");
    let change = format!(
        "ALTER TABLE \"{name}\" ENABLE ROW LEVEL SECURITY;\n\
         DROP POLICY IF EXISTS \"{policy}\" ON \"{name}\";\n\
         CREATE POLICY \"{policy}\" ON \"{name}\" USING {own} WITH CHECK {own}"
    );
    failed(database.run(&change).await, FAILED)?;
    answer(200, json!({ "ok": true, "table": name, "policy": policy, "column": owner }))
}

/// Tables with vectors for the AI: how they are called, quoted, and the first of
/// their columns that has some.
async fn vectors(database: &Database<'_>) -> Result<Vec<(String, String, Value)>, String> {
    const QUERY: &str = "
        SELECT DISTINCT ON (table_schema, table_name) table_schema, table_name, column_name
        FROM information_schema.columns
        WHERE udt_name = 'vector' AND table_schema NOT IN ('pg_catalog', 'information_schema')
        ORDER BY table_schema, table_name, column_name";
    let rows = database.rows(QUERY).await?;
    Ok(rows.into_iter().map(|mut row| {
        let [schema, table] = ["table_schema", "table_name"].map(|name| row[name].as_str().unwrap_or_default());
        (format!("{schema}.{table}"), format!("{}.{}", quoted(schema), quoted(table)), row["column_name"].take())
    }).collect())
}

fn has_databases() -> bool {
    var("DOABLE_APP_DB_ENABLED").map_or(true, |value| value != "0")
}

pub async fn embeddings(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    let database = open(&app, &id, user, None).await?;
    let none = |mode: &str| data(json!({ "mode": mode, "tables": [], "totalRows": 0 }));
    if !has_databases() {
        return none("fallback");
    }
    let Ok(found) = vectors(&database).await else { return none("worker-error") };
    let (mut tables, mut total) = (Vec::new(), 0);
    for (name, quoted, column) in found {
        let rows = database.count(&quoted).await.unwrap_or(0);
        total += rows;
        tables.push(json!({ "table": name, "column": column, "rows": rows }));
    }
    data(json!({ "mode": "per-app-db", "tables": tables, "totalRows": total }))
}

/// Those of another model cannot be compared with new ones.
pub async fn erase_embeddings(State(app): State<Shared>, User(user): User, Path(id): Path<String>, body: Json) -> Answer {
    let database = open(&app, &id, user, Some("Only an owner or admin can erase embeddings")).await?;
    if body.or_empty().value()?["confirm"] != "ERASE" {
        return fail(400, "Missing confirm token. Pass { \"confirm\": \"ERASE\" } to proceed.");
    }
    if !has_databases() {
        let why = "Per-app DB is disabled — vector rows could not be deleted in-place. \
                   Embeddings will be re-ingested on next access.";
        return answer(200, json!({ "ok": true, "mode": "fallback-stale", "message": why, "tables": [] }));
    }
    let found = match vectors(&database).await {
        Ok(found) => found,
        Err(why) => {
            let why = format!("Could not list vector tables: {why}.");
            return answer(503, json!({ "ok": false, "mode": "worker-error", "message": why, "tables": [] }));
        }
    };
    if found.is_empty() {
        let why = "No tables with vector columns found.";
        return answer(200, json!({ "ok": true, "mode": "per-app-db", "message": why, "tables": [] }));
    }
    let mut tables = Vec::new();
    for (name, quoted, _) in found {
        tables.push(match database.run(&format!("DELETE FROM {quoted}")).await {
            Ok(done) => json!({ "table": name, "deleted": done["rowCount"].as_i64().unwrap_or(0) }),
            Err(why) => json!({ "table": name, "deleted": 0, "error": why }),
        });
    }
    let all = tables.iter().all(|table| table.get("error").is_none());
    answer(200, json!({ "ok": all, "mode": "per-app-db", "tables": tables }))
}
