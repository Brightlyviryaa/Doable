//! What the AI is told about a project, a workspace or a user: Markdown files
//! that are kept in an environment of theirs.

use std::sync::LazyLock;

use rigo_common::db::Error;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    App,
    db::{Param, json as as_json},
    http::{Failure, fail},
    params,
};

/// The files that every project has.
static USUAL: LazyLock<Vec<Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../services/api/src/context/defaults.json")).expect("a list of files")
});

/// Names and contents of the files that every project has.
pub fn usual() -> impl Iterator<Item = (&'static str, &'static str)> {
    let text = |file: &'static Value, field: &str| file[field].as_str().unwrap_or_default();
    USUAL.iter().map(move |file| (text(file, "filename"), text(file, "defaultContent")))
}

/// Whose files they are.
pub struct Owner {
    find: &'static str,
    create: &'static str,
    values: Vec<Param>,
}

macro_rules! file {
    () => {
        r#"filename, content, updated_at AS "updatedAt""#
    };
}

impl Owner {
    pub fn project(id: Uuid) -> Self {
        Self {
            find: "
                SELECT id FROM environments WHERE project_id = $1 AND scope = 'project'
                ORDER BY created_at, id LIMIT 1",
            create: "
                INSERT INTO environments
                  (workspace_id, created_by, name, description, icon, color, scope, project_id)
                SELECT w.id, w.owner_id, coalesce(nullif(left(p.name, 100), ''), 'Project Knowledge'),
                  'Project context and knowledge files', '📁', 'green', 'project', p.id
                FROM projects p JOIN workspaces w ON w.id = p.workspace_id WHERE p.id = $1
                RETURNING id",
            values: vec![id.into()],
        }
    }

    pub fn workspace(id: &str) -> Self {
        Self {
            find: "
                SELECT id FROM environments
                WHERE workspace_id = $1 AND scope = 'workspace' AND project_id IS NULL AND user_id IS NULL
                ORDER BY created_at, id LIMIT 1",
            create: "
                INSERT INTO environments (workspace_id, created_by, name, description, icon, color, scope)
                SELECT id, owner_id, 'Workspace Knowledge', 'Workspace-level knowledge files', '🌐', 'blue',
                  'workspace'
                FROM workspaces WHERE id = $1
                RETURNING id",
            values: vec![id.into()],
        }
    }

    pub fn user(id: Uuid, workspace: &str) -> Self {
        Self {
            find: "
                SELECT id FROM environments WHERE user_id = $1 AND workspace_id = $2 AND scope = 'user'
                ORDER BY created_at, id LIMIT 1",
            create: "
                INSERT INTO environments
                  (workspace_id, created_by, name, description, icon, color, scope, user_id)
                VALUES ($2, $1, 'My Knowledge', 'Personal knowledge files', '👤', 'purple', 'user', $1)
                RETURNING id",
            values: vec![id.into(), workspace.into()],
        }
    }

    async fn find(&self, app: &App) -> Result<Option<String>, Error> {
        let row = app.db.one(self.find, &self.values).await?;
        Ok(row.and_then(|row| row["id"].as_str().map(str::to_owned)))
    }

    async fn environment(&self, app: &App) -> Result<String, Failure> {
        if let Some(id) = self.find(app).await? {
            return Ok(id);
        }
        app.db.one(self.create, &self.values).await?;
        // Someone else may have made one too. Then the first is used.
        match self.find(app).await? {
            Some(id) => Ok(id),
            None => fail(404, "Not found"),
        }
    }

    pub async fn files(&self, app: &App) -> Result<Vec<Value>, Failure> {
        const QUERY: &str = concat!(
            "SELECT ", file!(), " FROM environment_knowledge WHERE environment_id = $1 ORDER BY filename"
        );
        match self.find(app).await? {
            Some(id) => Ok(app.db.all(QUERY, params![id]).await?),
            None => Ok(Vec::new()),
        }
    }

    pub async fn read(&self, app: &App, name: &str) -> Result<Option<Value>, Failure> {
        const QUERY: &str =
            concat!("SELECT ", file!(), " FROM environment_knowledge WHERE environment_id = $1 AND filename = $2");
        match self.find(app).await? {
            Some(id) => Ok(app.db.one(QUERY, params![id, name]).await?),
            None => Ok(None),
        }
    }

    pub async fn write(&self, app: &App, name: &str, content: &str) -> Result<Option<Value>, Failure> {
        const QUERY: &str = concat!(
            "INSERT INTO environment_knowledge (environment_id, filename, content) VALUES ($1, $2, $3)
             ON CONFLICT (environment_id, filename) DO UPDATE SET content = excluded.content, updated_at = now()
             RETURNING ",
            file!()
        );
        Ok(app.db.one(QUERY, params![self.environment(app).await?, name, content]).await?)
    }

    /// Nothing if there is one with that name.
    pub async fn create(&self, app: &App, name: &str, content: &str) -> Result<Option<Value>, Failure> {
        const QUERY: &str = concat!(
            "INSERT INTO environment_knowledge (environment_id, filename, content) VALUES ($1, $2, $3)
             ON CONFLICT (environment_id, filename) DO NOTHING
             RETURNING ",
            file!()
        );
        Ok(app.db.one(QUERY, params![self.environment(app).await?, name, content]).await?)
    }

    /// Whether there was one with that name.
    pub async fn remove(&self, app: &App, name: &str) -> Result<bool, Failure> {
        const QUERY: &str = "DELETE FROM environment_knowledge WHERE environment_id = $1 AND filename = $2 RETURNING id";
        match self.find(app).await? {
            Some(id) => Ok(app.db.one(QUERY, params![id, name]).await?.is_some()),
            None => Ok(false),
        }
    }

    /// The files, with the usual ones that were missing.
    pub async fn complete(&self, app: &App) -> Result<Vec<Value>, Failure> {
        let files = self.files(app).await?;
        let missing: Vec<_> = usual()
            .filter(|(name, _)| !files.iter().any(|file| file["filename"] == *name))
            .map(|(name, content)| json!({ "name": name, "content": content }))
            .collect();
        if missing.is_empty() {
            return Ok(files);
        }
        const QUERY: &str = "
            INSERT INTO environment_knowledge (environment_id, filename, content)
            SELECT $1, file->>'name', file->>'content' FROM jsonb_array_elements($2::jsonb) file
            ON CONFLICT (environment_id, filename) DO NOTHING";
        app.db.all(QUERY, params![self.environment(app).await?, as_json(&missing.into())]).await?;
        self.files(app).await
    }
}

/// Lets the AI begin anew in a project, so that it is told what has changed.
/// Node hears of it.
pub async fn changed(app: &App, project: Uuid) -> Result<(), Failure> {
    const QUERY: &str = "
        WITH forgotten AS (
          UPDATE ai_sessions SET copilot_session_id = NULL, updated_at = now()
          WHERE project_id = $1 AND copilot_session_id IS NOT NULL
        )
        SELECT pg_notify('project_context', $1::uuid::text)::text AS told";
    app.db.all(QUERY, params![project]).await?;
    Ok(())
}
