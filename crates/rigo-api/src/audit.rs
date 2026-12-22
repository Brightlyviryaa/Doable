//! What admins of the platform did, and where they did it from.

use std::net::IpAddr;

use axum::{extract::FromRequestParts, http::request::Parts};
use serde_json::Value;
use uuid::Uuid;

use crate::{Shared, db::json, params};

/// Where a request says it comes from.
pub struct Client {
    pub address: Option<String>,
    pub agent: Option<String>,
}

impl FromRequestParts<Shared> for Client {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &Shared) -> Result<Self, Self::Rejection> {
        let text = |name: &str| parts.headers.get(name).and_then(|value| value.to_str().ok());
        let forwarded = || text("x-forwarded-for").and_then(|list| list.split(',').next());
        let address = text("cf-connecting-ip").or_else(forwarded).map(str::trim);
        // Something else is no reason to have no record at all.
        let address = address.and_then(|address| address.parse::<IpAddr>().ok()).map(|address| address.to_string());
        Ok(Self { address, agent: text("user-agent").map(str::to_owned) })
    }
}

/// What an admin did something to, or looked at.
pub enum Target<'a> {
    Everything,
    User(Uuid),
    Runtime(Uuid),
    /// A session of the AI, and the project it is about.
    Session(&'a str, Option<Uuid>),
    /// The kind and id of a thing, and the user, the workspace and the project that it is of.
    Of(Option<(&'a str, &'a str)>, Option<Uuid>, Option<Uuid>, Option<Uuid>),
}

/// Records what an admin did. When that fails, the action still counts.
pub async fn record(app: &Shared, admin: Uuid, client: &Client, action: &str, target: Target<'_>, details: &Value) {
    const QUERY: &str = "
        INSERT INTO admin_audit_log (actor_id, actor_email, actor_role, action, resource_type, resource_id,
          target_user_id, target_project_id, details, client_ip, user_agent, target_workspace_id)
        SELECT id, email, 'platform_admin', $2, $3, $4, $5::uuid, $6::uuid, $7, $8::inet, $9, $10::uuid
        FROM users WHERE id = $1";
    let mut workspace = None;
    let (kind, id, user, project) = match target {
        Target::Everything => (None, None, None, None),
        Target::User(user) => (Some("user"), Some(user.to_string()), Some(user), None),
        Target::Runtime(project) => (Some("project_runtime"), Some(project.to_string()), None, Some(project)),
        Target::Session(id, project) => (Some("ai_session"), Some(id.to_owned()), None, project),
        Target::Of(thing, user, of, project) => {
            workspace = of;
            (thing.map(|(kind, _)| kind), thing.map(|(_, id)| id.to_owned()), user, project)
        }
    };
    let values = params![
        admin, action, kind, id, user, project, json(details), client.address.as_deref(), client.agent.as_deref(),
        workspace,
    ];
    if let Err(error) = app.db.all(QUERY, values).await {
        tracing::warn!("could not record {action}: {error:#}");
    }
}
