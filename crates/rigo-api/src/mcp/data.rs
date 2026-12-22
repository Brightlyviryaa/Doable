//! The tools of the database that each app has, for the AI and for the app.

use serde_json::{Value, json};
use uuid::Uuid;

use super::Error;
use crate::{
    App,
    database::{Database, is_migration, is_table, number},
};

fn said(result: &Value, failed: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": result.to_string() }], "isError": failed })
}

/// What a query gave, or what is wrong with it.
fn rows(mut given: Value) -> Value {
    if given["ok"] != true {
        return said(&json!({ "ok": false, "error": given["error"] }), true);
    }
    let mut list = |name: &str| Some(given[name].take()).filter(Value::is_array).unwrap_or_else(|| json!([]));
    let (rows, fields) = (list("rows"), list("fields"));
    let count = given["rowCount"].as_i64().unwrap_or(0);
    said(&json!({ "ok": true, "rows": rows, "rowCount": count, "fields": fields, "truncated": given["truncated"] == true }), false)
}

/// Uses one, like `Server::call`. Without the name of a user, it is done as
/// `owner`, whose app it is.
pub async fn call(app: &App, project: Option<Uuid>, owner: &str, tool: &str, given: &Value) -> Result<Value, Error> {
    let project = project.ok_or("this database has no project")?;
    let database = Database { app, project };
    let text = |name: &str| given[name].as_str().unwrap_or_default();
    let user = given["app_user_id"].as_str();
    let values = Some(&given["params"]).filter(|values| values.is_array()).cloned().unwrap_or_else(|| json!([]));
    let most = number("DOABLE_APP_DB_ROW_CAP", 10_000);
    // Apps may know them as `data_query`.
    let tool = tool.strip_prefix("data").and_then(|rest| rest.strip_prefix(['.', '_'])).unwrap_or(tool);
    Ok(match tool {
        "query" => rows(database.ask(json!({
            "op": "query", "sql": text("sql"), "params": values, "app_user_id": user.unwrap_or(owner),
            "row_cap": given["row_cap"].as_f64().map_or(most, |count| (count as u64).clamp(1, most)),
            "timeout_ms": number("DOABLE_APP_DB_QUERY_TIMEOUT_MS", 5_000),
        })).await?),
        "exec" => rows(database.ask(json!({
            "op": "exec", "sql": text("sql"), "params": values, "app_user_id": user.unwrap_or(owner),
            "timeout_ms": number("DOABLE_APP_DB_EXEC_TIMEOUT_MS", 30_000),
        })).await?),
        "migrate" => {
            let name = text("migration_id");
            if !is_migration(name) {
                return Err("`migration_id` has 1 to 80 of a-z, 0-9, _ and -".into());
            }
            said(&database.migrate(name, text("sql")).await?, false)
        }
        "schema" => said(&json!({ "tables": database.tables().await? }), false),
        "inspect" => {
            let table = text("table");
            if !is_table(table) {
                return Err("`table` is not the name of a table".into());
            }
            let count = |name: &str, usual: f64| given[name].as_f64().unwrap_or(usual).max(0.0) as u64;
            let condition = match text("where") {
                "" => String::new(),
                long if long.len() > 1024 => return Err("`where` is too long".into()),
                condition => format!(" WHERE {condition}"),
            };
            let (limit, offset) = (count("limit", 50.0).clamp(1, 500), count("offset", 0.0));
            rows(database.ask(json!({
                "op": "query", "sql": format!("SELECT * FROM {table}{condition} LIMIT {limit} OFFSET {offset}"),
                "app_user_id": user.unwrap_or_default(),
            })).await?)
        }
        _ => return Err(format!("there is no tool {tool}").into()),
    })
}
