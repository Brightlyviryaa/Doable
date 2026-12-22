//! Security problems that were found in projects.

use std::time::Instant;

use axum::extract::{Path, State};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::{edit_project, open_project};
use crate::{
    App, Shared,
    db::json as as_json,
    http::{Answer, Failure, User, answer, fail},
    limits::MAX_READERS,
    params,
    scan,
    zod::is_uuid,
};

static SCANS: Semaphore = Semaphore::const_new(MAX_READERS);

pub async fn start(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    edit_project(&app, &project, user).await?;
    let _permit = SCANS.acquire().await?;
    let start = Instant::now();
    const CREATE: &str = "
        INSERT INTO security_scans (project_id, scan_type, status, started_at) VALUES ($1, 'full', 'running', now())
        RETURNING id";
    let scan = app.db.one(CREATE, params![&project]).await?.unwrap_or_default();
    let id = scan["id"].as_str().unwrap_or_default();
    let found = scan::scan(&app.projects.join(project.to_lowercase())).await;
    let found = match found {
        Ok(found) if save(&app, id, &found.problems).await.is_ok() => found,
        _ => {
            app.db.all("UPDATE security_scans SET status = 'failed', completed_at = now() WHERE id = $1", params![id]).await?;
            return fail(500, "Security scan failed");
        }
    };
    let scan = json!({
        "id": id, "projectId": project, "status": "completed", "findingsCount": found.problems.len(),
        "filesScanned": found.files, "duration": start.elapsed().as_millis() as u64,
    });
    answer(200, json!({ "scan": scan, "findings": problems(&app, id).await? }))
}

async fn save(app: &App, scan: &str, problems: &[Value]) -> Result<(), Failure> {
    // In the order they were found, which their times keep.
    const QUERY: &str = "
        WITH added AS (
          INSERT INTO security_findings (
            scan_id, severity, category, title, description, file_path, line_number, code_snippet, fix_suggestion, created_at)
          SELECT $1, severity, category, title, description, file_path, line_number, code_snippet, fix_suggestion,
            now() + row_number() OVER () * interval '1 microsecond'
          FROM jsonb_to_recordset($2::jsonb) AS found (
            severity text, category text, title text, description text, file_path text, line_number int,
            code_snippet text, fix_suggestion text)
        )
        UPDATE security_scans SET status = 'completed', findings_count = $3, completed_at = now() WHERE id = $1";
    app.db.all(QUERY, &[scan.into(), as_json(&problems.into()), (problems.len() as i64).into()]).await?;
    Ok(())
}

/// The worst first.
async fn problems(app: &App, scan: &str) -> Result<Vec<Value>, Failure> {
    const QUERY: &str = "
        SELECT id, severity, category, title, description, file_path AS \"filePath\", line_number AS \"lineNumber\",
          code_snippet AS \"codeSnippet\", fix_suggestion AS \"fixSuggestion\", dismissed, created_at AS \"createdAt\"
        FROM security_findings WHERE scan_id = $1
        ORDER BY array_position(ARRAY['critical', 'high', 'medium', 'low'], severity), created_at";
    Ok(app.db.all(QUERY, params![scan]).await?)
}

pub async fn results(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    open_project(&app, &project, user).await?;
    const QUERY: &str = "
        SELECT id, project_id AS \"projectId\", scan_type AS \"scanType\", status, findings_count AS \"findingsCount\",
          started_at AS \"startedAt\", completed_at AS \"completedAt\", created_at AS \"createdAt\"
        FROM security_scans WHERE project_id = $1 ORDER BY created_at DESC LIMIT 1";
    let scan = app.db.one(QUERY, params![&project]).await?;
    let problems = match &scan {
        Some(scan) => problems(&app, scan["id"].as_str().unwrap_or_default()).await?,
        None => Vec::new(),
    };
    answer(200, json!({ "scan": scan, "findings": problems }))
}

pub async fn dismiss(
    State(app): State<Shared>,
    User(user): User,
    Path((project, id)): Path<(String, String)>,
) -> Answer {
    edit_project(&app, &project, user).await?;
    const QUERY: &str = "
        UPDATE security_findings SET dismissed = true, dismissed_by = $3
        WHERE id = $1 AND scan_id IN (SELECT id FROM security_scans WHERE project_id = $2)
        RETURNING id, dismissed";
    let problem = if is_uuid(&id) { app.db.one(QUERY, params![&id, &project, user]).await? } else { None };
    match problem {
        Some(problem) => answer(200, json!({ "finding": problem })),
        None => fail(404, "Finding not found"),
    }
}
