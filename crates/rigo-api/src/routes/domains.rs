//! Domains of users for their published sites. They add the DNS record
//! themselves; once their domain can be found, Caddy serves the site.

use std::sync::LazyLock;

use axum::extract::{Path, State};
use regex::Regex;
use serde_json::{Value, json};
use tokio::{net::lookup_host, time::timeout};
use uuid::Uuid;

use super::check_project;
use crate::{
    Shared,
    db::is_duplicate,
    http::{Answer, Failure, Json, User, answer, data, fail, refuse},
    limits::LOOKUP_TIMEOUT,
    params,
    plans::limits,
    zod::{self, Schema, is_uuid, object, text},
};

static ADD: LazyLock<Schema> = LazyLock::new(|| object([("domain", text().min(4).max(253))]));

/// The project, for members of its workspace.
async fn find(app: &Shared, project: Uuid, user: Uuid) -> Result<Value, Failure> {
    const QUERY: &str = "
        SELECT p.subdomain, w.plan, m.role, l.custom_domains
        FROM projects p JOIN workspaces w ON w.id = p.workspace_id
        LEFT JOIN workspace_members m ON m.workspace_id = w.id AND m.user_id = $2
        LEFT JOIN platform_plan_limits l ON l.plan = w.plan::text
        WHERE p.id = $1 AND p.deleted_at IS NULL";
    let Some(project) = app.db.one(QUERY, params![project, user]).await? else {
        return fail(404, "Project not found");
    };
    if project["role"].is_null() { fail(403, "Not authorized") } else { Ok(project) }
}

pub async fn list(State(app): State<Shared>, User(user): User, Path(project): Path<String>) -> Answer {
    let project = check_project(&project)?;
    find(&app, project, user).await?;
    const QUERY: &str = "SELECT * FROM custom_domains WHERE project_id = $1 ORDER BY created_at DESC, id";
    data(app.db.all(QUERY, params![project]).await?)
}

fn is_domain(domain: &str, own: &str) -> bool {
    static DOMAIN: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^([a-z0-9]([a-z0-9-]*[a-z0-9])?\.)+[a-z]{2,}$").ok());
    let ours = |own: &str| domain == own || domain.ends_with(&format!(".{own}"));
    DOMAIN.as_ref().is_some_and(|pattern| pattern.is_match(domain)) && !ours(own) && !ours("doable.me")
}

pub async fn add(State(app): State<Shared>, User(user): User, Path(project): Path<String>, body: Json) -> Answer {
    let body = ADD.parse(&body.value().unwrap_or_else(|_| json!({}))).or_else(|issues| {
        refuse(400, json!({ "error": "Invalid domain", "details": zod::flatten(&issues) }))
    })?;
    let id = check_project(&project)?;
    let project = find(&app, id, user).await?;
    if project["role"] == "viewer" {
        return fail(403, "Not authorized");
    }
    let plan = limits(project["plan"].as_str().unwrap_or_default());
    if !project["custom_domains"].as_bool().unwrap_or(plan.domains) {
        return fail(403, "Custom domains require a Pro plan or higher. Please upgrade your workspace.");
    }
    let domain = body["domain"].as_str().unwrap_or_default().trim().to_lowercase();
    if !is_domain(&domain, &app.sites.domain) {
        return fail(400, "Invalid domain format. Use a valid domain like app.example.com");
    }
    if project["subdomain"].is_null() {
        return fail(400, "Project must be published at least once before adding a custom domain");
    }
    let Some(target) = &app.sites.target else {
        return fail(503, "Custom domains are not set up on this server");
    };
    const QUERY: &str = "
        INSERT INTO custom_domains (project_id, domain, cname_target, created_by) VALUES ($1, $2, $3, $4) RETURNING *";
    match app.db.one(QUERY, params![id, domain, target, user]).await {
        Err(error) if is_duplicate(&error) => fail(409, "This domain is already in use by another project"),
        added => answer(201, json!({ "data": added? })),
    }
}

/// The domain, and the role of the user where it belongs.
async fn find_domain(app: &Shared, id: &str, user: Uuid) -> Result<(Value, String), Failure> {
    let id = Some(id).filter(|id| is_uuid(id));
    let domain = app.db.one("SELECT * FROM custom_domains WHERE id = $1", params![id]).await?;
    let project = domain.as_ref().and_then(|domain| domain["project_id"].as_str()?.parse().ok());
    let (Some(domain), Some(project)) = (domain, project) else { return fail(404, "Domain not found") };
    let project = find(app, project, user).await?;
    Ok((domain, project["role"].as_str().unwrap_or_default().to_owned()))
}

/// Serves the domains that are active, with or without one more.
async fn serve(app: &Shared, with: Option<&str>, without: Option<&str>) -> Result<(), Failure> {
    const QUERY: &str = "
        SELECT domain, p.subdomain FROM custom_domains d JOIN projects p ON p.id = d.project_id
        WHERE (d.status = 'active' OR d.id = $1) AND d.id IS DISTINCT FROM $2 AND p.subdomain IS NOT NULL
        ORDER BY d.created_at";
    let domains = app.db.all(QUERY, params![with, without]).await?;
    app.sites.apply(&domains).await.map_err(|error| Failure::Internal(format!("cannot change Caddy: {error}")))
}

pub async fn remove(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    let (domain, role) = find_domain(&app, &id, user).await?;
    if !["admin", "owner"].contains(&role.as_str()) {
        return fail(403, "Not authorized — admin or owner role required");
    }
    let _lock = app.sites.lock.lock().await;
    if domain["status"] == "active" {
        serve(&app, None, Some(&id)).await?;
    }
    app.db.all("DELETE FROM custom_domains WHERE id = $1", params![&id]).await?;
    data(json!({ "id": id, "removed": true }))
}

pub async fn verify(State(app): State<Shared>, User(user): User, Path(id): Path<String>) -> Answer {
    let (domain, role) = find_domain(&app, &id, user).await?;
    if role == "viewer" {
        return fail(403, "Not authorized");
    }
    if domain["status"] == "active" {
        return data(domain);
    }
    let name = domain["domain"].as_str().unwrap_or_default();
    // Behind Cloudflare, a domain does not tell where it points to.
    let found = timeout(LOOKUP_TIMEOUT, lookup_host((name, 443))).await;
    let error = if found.is_ok_and(|found| found.is_ok_and(|mut addresses| addresses.next().is_some())) {
        None
    } else {
        Some(format!(
            "DNS lookup failed for {name}. Make sure you've added the CNAME record in your Cloudflare DNS."
        ))
    };
    let _lock = app.sites.lock.lock().await;
    if error.is_none() {
        serve(&app, Some(&id), None).await?;
    }
    const QUERY: &str = "
        UPDATE custom_domains SET
          status = CASE WHEN $2::text IS NULL THEN 'active' ELSE status END,
          ssl_status = CASE WHEN $2::text IS NULL THEN 'active' ELSE ssl_status END,
          verification_errors = $2, last_checked_at = now()
        WHERE id = $1 RETURNING *";
    app.db.one(QUERY, params![&id, error]).await?.map_or_else(|| fail(404, "Domain not found"), data)
}

#[cfg(test)]
mod tests {
    use super::is_domain;

    #[test]
    fn domains() {
        for domain in ["app.example.com", "a-b.example", "xn--a.example", "notdoable.me"] {
            assert!(is_domain(domain, "sites.example"), "{domain}");
        }
        for domain in ["example", "a..com", "-a.com", "a.com {", "doable.me", "x.doable.me", "a.sites.example", "1.2.3.4"] {
            assert!(!is_domain(domain, "sites.example"), "{domain}");
        }
    }
}
