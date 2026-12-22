//! Brings the database up to date: runs each `.sql` file that has not run yet,
//! in the order of their names.

use std::{collections::BTreeMap, path::Path};

use rigo_common::db::Error;
use tokio_postgres::{Client, error::DbError};

/// Why a file may fail and still count as done: what it makes already exists,
/// or it changes something that belongs to another role.
fn harmless(error: &DbError) -> bool {
    let message = error.message();
    match error.code().code() {
        "42P07" | "42701" | "42710" | "42723" | "42P16" | "42501" => true,
        "0A000" => message.contains("policy") || (message.contains("extension") && message.contains("not available")),
        _ => false,
    }
}

/// Files in a later folder win over those with the same name in earlier ones.
/// Returns how many ran.
pub async fn run(client: &mut Client, folders: &[&Path]) -> Result<usize, Error> {
    client
        .batch_execute(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
               name TEXT PRIMARY KEY,
               applied_at TIMESTAMPTZ NOT NULL DEFAULT now()
             )",
        )
        .await?;
    let mut files = BTreeMap::new();
    for folder in folders {
        for entry in std::fs::read_dir(folder).map_err(|error| format!("{}: {error}", folder.display()))? {
            let path = entry?.path();
            if path.extension().is_some_and(|extension| extension == "sql")
                && let Some(name) = path.file_name().and_then(|name| name.to_str())
            {
                files.insert(name.to_owned(), path);
            }
        }
    }
    for row in client.query("SELECT name FROM schema_migrations", &[]).await? {
        files.remove(row.try_get::<_, &str>(0)?);
    }

    const DONE: &str = "INSERT INTO schema_migrations (name) VALUES ($1) ON CONFLICT DO NOTHING";
    let count = files.len();
    for (name, path) in files {
        tracing::info!("applying {name}");
        let content = std::fs::read_to_string(&path)?;
        let work = client.transaction().await?;
        match work.batch_execute(&content).await {
            Ok(()) => {
                work.execute(DONE, &[&name]).await?;
                work.commit().await?;
            }
            Err(error) => {
                work.rollback().await?;
                let Some(reason) = error.as_db_error().filter(|error| harmless(error)) else {
                    return Err(format!("{name}: {error:#}").into());
                };
                tracing::warn!("skipped {name}: {}", reason.message());
                client.execute(DONE, &[&name]).await?;
            }
        }
    }
    Ok(count)
}
