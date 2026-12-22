//! For admins of the platform: who signs in with a second factor, and removing it
//! for someone who lost theirs.

use axum::extract::{Path, State};
use serde_json::json;
use uuid::Uuid;

use crate::{
    Shared,
    audit::{Client, Target, record},
    http::{Answer, PlatformAdmin, answer, fail},
    params,
};

pub async fn list_users(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    const QUERY: &str = "
        SELECT u.id AS \"userId\", u.email, u.display_name AS \"displayName\", f.verified_at AS \"verifiedAt\",
          f.last_used_at AS \"lastUsedAt\",
          (SELECT count(*)::int FROM mfa_recovery_codes c WHERE c.user_id = u.id AND c.used_at IS NULL)
            AS \"unusedRecoveryCodes\"
        FROM users u JOIN user_mfa_factors f ON f.user_id = u.id
        WHERE f.verified_at IS NOT NULL ORDER BY f.verified_at DESC";
    answer(200, json!({ "users": app.db.all(QUERY, &[]).await? }))
}

pub async fn reset(
    State(app): State<Shared>,
    PlatformAdmin(me): PlatformAdmin,
    client: Client,
    Path(user): Path<String>,
) -> Answer {
    let Ok(user) = user.parse::<Uuid>() else { return fail(404, "User not found") };
    // Also signs them out everywhere.
    const QUERY: &str = "
        WITH factors AS (DELETE FROM user_mfa_factors WHERE user_id = $1 RETURNING verified_at),
          codes AS (DELETE FROM mfa_recovery_codes WHERE user_id = $1),
          sessions AS (DELETE FROM refresh_tokens WHERE user_id = $1)
        SELECT count(verified_at) > 0 AS had FROM factors";
    let had = app.db.one(QUERY, params![user]).await?.unwrap_or_default()["had"].clone();
    record(&app, me, &client, "mfa.reset", Target::User(user), &json!({ "previouslyEnabled": had })).await;
    answer(200, json!({ "ok": true, "hadFactor": had }))
}
