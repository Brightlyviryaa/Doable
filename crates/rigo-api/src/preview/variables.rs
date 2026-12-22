//! What the server of a project finds in its environment.

use indexmap::IndexMap;
use serde_json::Value;
use uuid::Uuid;

use crate::{Shared, http::Failure, integrations, params, routes::variables};

const PUBLIC: [&str; 4] = ["VITE_", "NEXT_PUBLIC_", "NUXT_PUBLIC_", "PUBLIC_"];

fn text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()).filter(|text| !text.is_empty()),
        other => Some(other.to_string()),
    }
}

/// The keys of the services that are connected, by the names that apps expect.
async fn services(app: &Shared, workspace: &str, project: Uuid, user: Option<Uuid>) -> Result<IndexMap<String, String>, Failure> {
    const CONNECTED: &str = "
        SELECT DISTINCT ON (integration_id) id, integration_id AS service FROM integration_connections
        WHERE workspace_id = $1 AND status = 'active'
          AND (scope = 'workspace' OR (scope = 'project' AND project_id = $2) OR (scope = 'user' AND user_id = $3))
        ORDER BY integration_id, scope DESC, updated_at DESC";
    let mut found = IndexMap::new();
    for row in app.db.all(CONNECTED, params![workspace, project, user]).await? {
        let (Some(id), Some(connection)) = (row["service"].as_str(), row["id"].as_str()) else { continue };
        let Some(names) = integrations::find(id).map(|service| &service["envKeyMap"]).filter(|names| names.is_object()) else {
            continue;
        };
        let keys = match integrations::credentials(app, connection, workspace).await {
            Ok(keys) => keys.unwrap_or_default(),
            Err(error) => {
                tracing::warn!("the keys of {id} cannot be read: {error:?}");
                continue;
            }
        };
        for kind in ["client", "server"] {
            for (field, name) in names[kind].as_object().into_iter().flatten() {
                let Some(name) = name.as_str() else { continue };
                // By such a name, a secret would be in what browsers load.
                let hidden = kind == "server" && PUBLIC.iter().any(|start| name.starts_with(start));
                if let Some(value) = text(&keys[field]).filter(|_| !hidden) {
                    found.insert(name.into(), value);
                }
            }
        }
    }
    Ok(found)
}

/// Other names for the same, which some frameworks need.
fn alias(found: &mut IndexMap<String, String>, next: bool) {
    let mut copy = |from: &str, to: String| {
        if let Some(value) = found.get(from).filter(|value| !value.is_empty()).cloned()
            && found.get(&to).is_none_or(String::is_empty)
        {
            found.insert(to, value);
        }
    };
    for name in ["SUPABASE_URL", "SUPABASE_ANON_KEY"] {
        copy(&format!("VITE_{name}"), name.into());
    }
    if next {
        let names: Vec<_> = found.keys().filter(|name| name.starts_with("VITE_")).cloned().collect();
        let mut copy = |from: &String| {
            let to = format!("NEXT_PUBLIC_{}", &from[5..]);
            let value = found[from].clone();
            if !value.is_empty() && found.get(&to).is_none_or(String::is_empty) {
                found.insert(to, value);
            }
        };
        names.iter().for_each(&mut copy);
    }
}

pub async fn read(app: &Shared, workspace: &str, project: Uuid, user: Option<Uuid>, target: &str, next: bool) -> Result<IndexMap<String, String>, Failure> {
    let mut found = services(app, workspace, project, user).await?;
    for (name, value) in variables(app, workspace, Some(&project.to_string()), target).await? {
        if let Value::String(value) = value {
            found.insert(name, value);
        }
    }
    alias(&mut found, next);
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_names() {
        let mut found = IndexMap::from([("VITE_SUPABASE_URL", "u"), ("VITE_A", "a"), ("NEXT_PUBLIC_A", "b")].map(|(a, b)| (a.to_owned(), b.to_owned())));
        alias(&mut found, true);
        assert_eq!(found["SUPABASE_URL"], "u");
        assert_eq!((&*found["NEXT_PUBLIC_A"], &*found["NEXT_PUBLIC_SUPABASE_URL"]), ("b", "u"));
    }
}
