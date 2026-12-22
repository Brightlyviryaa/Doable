//! The database that each app has.

mod pool;
mod statements;

use aws_lc_rs::digest::{SHA256, digest};
use serde_json::{Value, json};
use uuid::Uuid;

pub use pool::Databases;

use crate::App;

pub struct Database<'a> {
    pub app: &'a App,
    pub project: Uuid,
}

pub fn hash(text: &str) -> String {
    hex::encode(digest(&SHA256, text.as_bytes()))
}

/// A limit that the environment may set.
pub fn number(name: &str, usual: u64) -> u64 {
    std::env::var(name).ok().and_then(|value| value.trim().parse().ok()).unwrap_or(usual)
}

/// Names that the environment may set.
fn list(name: &str, usual: &str) -> Vec<String> {
    let names = std::env::var(name).unwrap_or_else(|_| usual.into());
    names.split(',').map(|name| name.trim().to_lowercase()).filter(|name| !name.is_empty()).collect()
}

/// A name in a query, whatever is in it.
pub fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl Database<'_> {
    /// What it answered, which can be that something is wrong with the query.
    pub async fn ask(&self, request: Value) -> Result<Value, String> {
        self.app.databases.ask(self.project, &request).await
    }

    /// Runs statements as the owner of the database, whom its rules do not stop.
    pub async fn run(&self, statements: &str) -> Result<Value, String> {
        let answer = self.ask(json!({ "op": "exec", "sql": statements })).await?;
        if answer["ok"] == true {
            return Ok(answer);
        }
        let part = |name: &str| answer["error"][name].as_str().unwrap_or_default().to_owned();
        Err(format!("{}: {}", part("code"), part("message")))
    }

    pub async fn rows(&self, query: &str) -> Result<Vec<Value>, String> {
        Ok(match self.run(query).await?["rows"].take() {
            Value::Array(rows) => rows,
            _ => Vec::new(),
        })
    }

    /// How many rows a table has. `table` is quoted.
    pub async fn count(&self, table: &str) -> Result<i64, String> {
        let rows = self.rows(&format!("SELECT count(*)::int AS n FROM {table}")).await?;
        Ok(rows.first().and_then(|row| row["n"].as_i64()).unwrap_or(0))
    }

    /// Its tables, with who may see what in them.
    pub async fn tables(&self) -> Result<Value, String> {
        const TABLES: &str = r"
            SELECT c.relname AS name, c.relrowsecurity AS rls FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname = 'public' AND c.relkind = 'r' AND c.relname NOT LIKE '\_doable\_%' ORDER BY c.relname";
        const COLUMNS: &str = "
            SELECT table_name, column_name AS name, data_type AS type, is_nullable = 'YES' AS nullable
            FROM information_schema.columns WHERE table_schema = 'public' ORDER BY table_name, ordinal_position";
        const INDEXES: &str = "SELECT tablename AS table_name, indexdef FROM pg_indexes WHERE schemaname = 'public'";
        const RULES: &str = "
            SELECT tablename AS table_name, policyname AS name, cmd AS command, qual AS using_expr,
              with_check AS with_check_expr
            FROM pg_policies WHERE schemaname = 'public'";
        let tables = self.rows(TABLES).await?;
        let columns = self.rows(COLUMNS).await?;
        let indexes = self.rows(INDEXES).await?;
        let rules = self.rows(RULES).await?;
        let mut found = Vec::new();
        for table in tables {
            let name = &table["name"];
            let of = |rows: &[Value], fields: &[&str]| -> Value {
                let rows = rows.iter().filter(|row| row["table_name"] == *name);
                rows.map(|row| fields.iter().map(|field| ((*field).to_owned(), row[*field].clone())).collect::<Value>()).collect()
            };
            let indexes: Value =
                indexes.iter().filter(|row| row["table_name"] == *name).map(|row| row["indexdef"].clone()).collect();
            found.push(json!({
                "name": name,
                "rowCount": self.count(&quoted(name.as_str().unwrap_or_default())).await.unwrap_or(0),
                "columns": of(&columns, &["name", "type", "nullable"]),
                "indexes": indexes,
                "policies": of(&rules, &["name", "command", "using_expr", "with_check_expr"]),
                "rls_enabled": table["rls"] == true,
            }));
        }
        Ok(found.into())
    }

    /// Changes the database once. The same name again changes nothing. `name` is
    /// checked by `is_migration`.
    pub async fn migrate(&self, name: &str, statements: &str) -> Result<Value, String> {
        const LEDGER: &str = "
            CREATE TABLE IF NOT EXISTS _doable_migrations (migration_id text PRIMARY KEY, sql_hash text NOT NULL,
              applied_at timestamptz NOT NULL DEFAULT now())";
        let hash = hash(statements);
        self.run(LEDGER).await?;
        let known = self.rows(&format!("SELECT sql_hash FROM _doable_migrations WHERE migration_id = '{name}'")).await?;
        if let Some(known) = known.first() {
            return Ok(json!({
                "applied": false, "reason": "already_applied", "migration_id": name, "sql_hash": hash,
                "sql_hash_matches": known["sql_hash"] == *hash,
            }));
        }
        let statements = statements.trim_end();
        let statements = statements.strip_suffix(';').unwrap_or(statements);
        // Together, or not at all.
        self.run(&format!(
            "{statements};\nINSERT INTO _doable_migrations (migration_id, sql_hash) VALUES ('{name}', '{hash}') \
             ON CONFLICT (migration_id) DO NOTHING"
        ))
        .await?;
        Ok(json!({ "applied": true, "migration_id": name, "sql_hash": hash }))
    }
}

pub fn is_migration(name: &str) -> bool {
    let known = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-');
    (1..=80).contains(&name.len()) && name.bytes().all(known)
}

/// The name of a table that people may change. It can be put in a query.
pub fn is_table(name: &str) -> bool {
    let known = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_';
    let start = name.bytes().next().is_some_and(|byte| byte.is_ascii_lowercase() || byte == b'_');
    start && name.len() <= 63 && name.bytes().all(known) && !name.starts_with("_doable_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_in_queries() {
        assert!(is_table("orders_2") && is_table("_x") && is_migration("001_init-a"));
        for name in ["", "Orders", "a\"b", "2a", "_doable_migrations", "a b", "é", &"a".repeat(64)] {
            assert!(!is_table(name), "{name}");
        }
        for name in ["", "a'b", "A", &"a".repeat(81)] {
            assert!(!is_migration(name), "{name}");
        }
        assert_eq!(quoted("a\"b"), "\"a\"\"b\"");
    }
}
