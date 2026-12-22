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

/// Records what was done to a user. When that fails, the action still counts.
pub async fn record(app: &Shared, admin: Uuid, client: &Client, action: &str, target: Uuid, details: &Value) {
    const QUERY: &str = "
        INSERT INTO admin_audit_log (actor_id, actor_email, actor_role, action, resource_type, resource_id,
          target_user_id, details, client_ip, user_agent)
        SELECT id, email, 'platform_admin', $2, 'user', $3::text, $3::uuid, $4, $5::inet, $6
        FROM users WHERE id = $1";
    let values =
        params![admin, action, target, json(details), client.address.as_deref(), client.agent.as_deref()];
    if let Err(error) = app.db.all(QUERY, values).await {
        tracing::warn!("could not record {action}: {error:#}");
    }
}
