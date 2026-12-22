//! Workspaces and who is in them.

use std::sync::LazyLock;

use axum::extract::{Path, State};
use reqwest::Url;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{admin_users::ROLES, environments::start_with};
use crate::{
    Shared,
    http::{Answer, Failure, Json, User, answer, data, fail},
    mail,
    newcomers::{Start, create_workspace},
    params,
    plans::limits,
    zod::{self, Rule, Schema, object, one_of, text, uuid},
};

type One = Path<String>;
type Two = Path<(String, String)>;

static CREATE: LazyLock<Schema> = LazyLock::new(|| {
    let visible = text().rule(Rule::Min(1, Some("Name cannot be empty after sanitization")));
    object([
        ("name", Schema::Then(text().min(1).max(100).into(), zod::without_tags, visible.into())),
        ("slug", text().min(3).max(48).rule(Rule::Pattern(is_slug, "Invalid"))),
        ("description", text().max(500).optional()),
        ("environmentId", uuid().optional()),
    ])
});
static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    let name = Schema::Then(text().min(1).max(100).into(), zod::without_tags, text().min(1).into());
    let url = Rule::Pattern(|text| Url::parse(text).is_ok(), "Invalid url");
    object([
        ("name", name.optional()),
        ("description", text().max(500).optional()),
        ("avatarUrl", text().rule(url).optional()),
    ])
});
static ROLE: LazyLock<Schema> = LazyLock::new(|| object([("role", one_of(&["admin", "member", "viewer"]))]));
static INVITE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("email", text().rule(Rule::Pattern(zod::is_email, "Invalid email"))),
        ("role", one_of(&["admin", "member", "viewer"])),
    ])
});
static OWNER: LazyLock<Schema> = LazyLock::new(|| object([("newOwnerId", uuid())]));
static TOKEN: LazyLock<Schema> = LazyLock::new(|| object([("token", text().min(1))]));

const MISSING: &str = "Workspace not found";
const NO_MEMBER: &str = "Member not found";
const NO_INVITE: &str = "Invalid, expired, or already accepted invite";
/// Instead of an address, for an invite that anyone with the link can use.
const LINK: &str = "__invite_link__";

fn is_slug(text: &str) -> bool {
    let is_edge = |byte: Option<&u8>| byte.is_some_and(|byte| *byte != b'-');
    let bytes = text.as_bytes();
    is_edge(bytes.first())
        && is_edge(bytes.last())
        && bytes.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

pub async fn create(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.fields(&CREATE)?;
    // Whoever pays for a workspace does not start again with the free plan.
    const BEST: &str =
        "SELECT coalesce(max(plan), 'free')::text AS plan FROM workspaces WHERE owner_id = $1";
    let best = app.db.one(BEST, params![user]).await?.unwrap_or_default();
    let start = Start {
        id: Uuid::new_v4(),
        name: body["name"].as_str().unwrap_or_default(),
        slug: body["slug"].as_str().unwrap_or_default(),
        description: body["description"].as_str(),
        plan: best["plan"].as_str().unwrap_or("free"),
    };
    let Some(workspace) = create_workspace(&app, &user.to_string(), start).await? else {
        return fail(409, "A workspace with this slug already exists");
    };
    if let (Some(environment), Some(id)) = (body["environmentId"].as_str(), workspace["id"].as_str())
        && let Err(Failure::Internal(error)) = start_with(&app, id, environment, user).await
    {
        tracing::error!("a new workspace does not have its environment: {error}");
    }
    answer(201, json!({ "data": workspace }))
}

async fn role(app: &Shared, workspace: &str, user: Uuid) -> Result<Option<String>, Failure> {
    const QUERY: &str = "SELECT role FROM workspace_members WHERE workspace_id = $1 AND user_id = $2";
    let row = app.db.one(QUERY, params![workspace, user]).await?;
    Ok(row.and_then(|row| row["role"].as_str().map(str::to_owned)))
}

/// The role of the user, who needs at least this one.
async fn need(app: &Shared, workspace: &str, user: Uuid, least: &str) -> Result<String, Failure> {
    if !zod::is_uuid(workspace) {
        return fail(400, "Invalid workspace id");
    }
    let Some(role) = role(app, workspace, user).await? else {
        return fail(403, "Not a member of this workspace");
    };
    let level = |name: &str| ROLES.iter().position(|role| *role == name);
    if level(&role) < level(least) {
        return fail(403, &format!("Requires {least} role or higher"));
    }
    Ok(role)
}

async fn find(app: &Shared, workspace: &str) -> Answer {
    match app.db.one("SELECT * FROM workspaces WHERE id = $1", params![workspace]).await? {
        Some(workspace) => data(workspace),
        None => fail(404, MISSING),
    }
}

/// The user's own, with the credits all members have together.
pub async fn list(State(app): State<Shared>, User(user): User) -> Answer {
    const QUERY: &str = "
        SELECT w.*, me.role AS \"userRole\",
          (SELECT count(*)::int FROM workspace_members m WHERE m.workspace_id = w.id) AS \"memberCount\",
          credit.members, credit.day, credit.day_total, credit.month, credit.rollover
        FROM workspace_members me JOIN workspaces w ON w.id = me.workspace_id
        CROSS JOIN LATERAL (
          SELECT count(*)::int AS members,
            sum(daily_credits::int8 - CASE WHEN daily_reset_at <= now() THEN 0 ELSE daily_credits_used END)::float8
              AS day,
            sum(daily_credits::int8)::float8 AS day_total,
            sum(monthly_credits::int8 - CASE WHEN monthly_reset_at <= now() THEN 0 ELSE monthly_credits_used END)::float8
              AS month,
            sum(rollover_credits::int8)::float8 AS rollover
          FROM credit_balances WHERE workspace_id = w.id
        ) credit
        WHERE me.user_id = $1 ORDER BY w.updated_at DESC";
    let mut rows = app.db.all(QUERY, params![user]).await?;
    for row in rows.iter_mut().filter_map(Value::as_object_mut) {
        let [members, day, day_total, month, rollover] = ["members", "day", "day_total", "month", "rollover"]
            // "Unlimited" is the most an int4 holds, also for several members.
            .map(|name| row.shift_remove(name).and_then(|sum| sum.as_i64()).map_or(0, |sum| sum.min(i32::MAX.into())));
        let credits = json!({
            "dailyRemaining": day, "dailyTotal": day_total, "monthlyRemaining": month, "rolloverCredits": rollover,
        });
        row.insert("credits".into(), if members == 0 { Value::Null } else { credits });
    }
    data(rows)
}

pub async fn read(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    need(&app, &workspace, user, "viewer").await?;
    find(&app, &workspace).await
}

pub async fn update(State(app): State<Shared>, User(user): User, Path(workspace): One, body: Json) -> Answer {
    need(&app, &workspace, user, "admin").await?;
    let body = body.fields(&UPDATE)?;
    if body.as_object().is_none_or(|fields| fields.is_empty()) {
        return find(&app, &workspace).await;
    }
    const QUERY: &str = "
        UPDATE workspaces SET name = coalesce($2, name), description = coalesce($3, description),
          avatar_url = coalesce($4, avatar_url)
        WHERE id = $1 RETURNING *";
    let [name, description, avatar] = ["name", "description", "avatarUrl"].map(|field| body[field].as_str());
    match app.db.one(QUERY, params![&workspace, name, description, avatar]).await? {
        Some(workspace) => data(workspace),
        None => fail(404, MISSING),
    }
}

pub async fn remove(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    need(&app, &workspace, user, "owner").await?;
    match app.db.one("DELETE FROM workspaces WHERE id = $1 RETURNING id", params![&workspace]).await? {
        Some(_) => data(json!({ "id": workspace, "deleted": true })),
        None => fail(404, MISSING),
    }
}

/// Gives the workspace to another member. The old owner becomes an admin.
pub async fn transfer(State(app): State<Shared>, User(user): User, Path(workspace): One, body: Json) -> Answer {
    need(&app, &workspace, user, "owner").await?;
    let body = body.fields(&OWNER)?;
    // All at once, so that there is always exactly one owner.
    const QUERY: &str = "
        WITH chosen AS (SELECT user_id FROM workspace_members WHERE workspace_id = $1 AND user_id = $3),
        roles AS (
          UPDATE workspace_members m
          SET role = (CASE WHEN m.user_id = $3 THEN 'owner' ELSE 'admin' END)::workspace_role
          FROM chosen WHERE m.workspace_id = $1 AND m.user_id IN ($2, $3)
        )
        UPDATE workspaces SET owner_id = user_id FROM chosen WHERE id = $1 RETURNING id";
    if app.db.one(QUERY, params![&workspace, user, body["newOwnerId"].as_str()]).await?.is_none() {
        return fail(400, "User is not a member of this workspace");
    }
    find(&app, &workspace).await
}

pub async fn members(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    need(&app, &workspace, user, "viewer").await?;
    const QUERY: &str = "
        SELECT m.*, u.email, u.display_name, u.avatar_url
        FROM workspace_members m JOIN users u ON u.id = m.user_id
        WHERE m.workspace_id = $1 ORDER BY m.role, m.joined_at";
    data(app.db.all(QUERY, params![&workspace]).await?)
}

pub async fn set_role(
    State(app): State<Shared>,
    User(user): User,
    Path((workspace, member)): Two,
    body: Json,
) -> Answer {
    need(&app, &workspace, user, "owner").await?;
    let body = body.fields(&ROLE)?;
    let member = member.parse::<Uuid>().ok();
    if member == Some(user) {
        return fail(400, "Cannot change your own role");
    }
    const QUERY: &str = "
        UPDATE workspace_members SET role = $3 WHERE workspace_id = $1 AND user_id = $2 RETURNING *";
    match app.db.one(QUERY, params![&workspace, member, body["role"].as_str()]).await? {
        Some(member) => data(member),
        None => fail(404, NO_MEMBER),
    }
}

pub async fn remove_member(State(app): State<Shared>, User(user): User, Path((workspace, member)): Two) -> Answer {
    let mine = need(&app, &workspace, user, "admin").await?;
    let Ok(target) = member.parse::<Uuid>() else { return fail(404, NO_MEMBER) };
    if target == user {
        return fail(400, "Cannot remove yourself. Use leave workspace instead.");
    }
    const OWNED: &str = "SELECT id FROM workspaces WHERE id = $1 AND owner_id = $2";
    if app.db.one(OWNED, params![&workspace, target]).await?.is_some() {
        return fail(400, "Cannot remove the workspace owner");
    }
    let theirs = role(&app, &workspace, target).await?;
    if mine != "owner" && matches!(theirs.as_deref(), Some("admin" | "owner")) {
        return fail(403, "Only workspace owners can remove admins");
    }
    const QUERY: &str = "
        DELETE FROM workspace_members WHERE workspace_id = $1 AND user_id = $2 RETURNING user_id";
    match app.db.one(QUERY, params![&workspace, target]).await? {
        Some(_) => data(json!({ "workspaceId": workspace, "userId": member, "removed": true })),
        None => fail(404, NO_MEMBER),
    }
}

pub async fn invites(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    need(&app, &workspace, user, "admin").await?;
    const QUERY: &str = "
        SELECT * FROM workspace_invites
        WHERE workspace_id = $1 AND accepted_at IS NULL AND expires_at > now() ORDER BY created_at DESC";
    data(app.db.all(QUERY, params![&workspace]).await?)
}

pub async fn revoke_invite(State(app): State<Shared>, User(user): User, Path((workspace, invite)): Two) -> Answer {
    need(&app, &workspace, user, "admin").await?;
    const QUERY: &str = "DELETE FROM workspace_invites WHERE id = $1 AND workspace_id = $2 RETURNING id";
    match app.db.one(QUERY, params![invite.parse::<Uuid>().ok(), &workspace]).await? {
        Some(_) => data(json!({ "inviteId": invite, "revoked": true })),
        None => fail(404, "Invite not found"),
    }
}

/// An invite for a week, with a token that nobody can guess.
async fn new_invite(app: &Shared, workspace: &str, email: &str, role: &Value, by: Uuid) -> Result<Value, Failure> {
    let mut token = [0; 32];
    getrandom::fill(&mut token).map_err(|error| error.to_string())?;
    const QUERY: &str = "
        INSERT INTO workspace_invites (workspace_id, email, role, token, invited_by, expires_at)
        VALUES ($1, $2, $3, $4, $5, now() + interval '7 days') RETURNING *";
    let values = params![workspace, email, role.as_str(), hex::encode(token), by];
    Ok(app.db.one(QUERY, values).await?.unwrap_or_default())
}

/// Sends an email with the invite.
pub async fn invite(State(app): State<Shared>, User(user): User, Path(workspace): One, body: Json) -> Answer {
    need(&app, &workspace, user, "admin").await?;
    let body = body.fields(&INVITE)?;
    let given = body["email"].as_str().unwrap_or_default();
    let email = given.to_lowercase();
    const FIND: &str = "
        SELECT w.name, w.plan::text AS plan, l.max_members, coalesce(me.display_name, me.email) AS inviter,
          (SELECT count(*) FROM workspace_members WHERE workspace_id = w.id)::int AS members,
          EXISTS (SELECT 1 FROM workspace_members m JOIN users u ON u.id = m.user_id
            WHERE m.workspace_id = w.id AND lower(u.email) = $3) AS joined
        FROM workspaces w JOIN users me ON me.id = $2
        LEFT JOIN platform_plan_limits l ON l.plan = w.plan::text WHERE w.id = $1";
    let Some(found) = app.db.one(FIND, params![&workspace, user, &email]).await? else { return fail(404, MISSING) };
    if found["joined"] == true {
        return fail(409, "User is already a member of this workspace");
    }
    let plan = found["plan"].as_str().unwrap_or_default();
    let most = found["max_members"].as_i64().or(limits(plan).members);
    if let Some(most) = most.filter(|most| found["members"].as_i64().unwrap_or(0) >= *most) {
        return fail(403, &format!("Member limit reached ({most} for {plan} plan). Upgrade to invite more."));
    }
    let invite = new_invite(&app, &workspace, &email, &body["role"], user).await?;
    let text = |value: &'_ Value| value.as_str().unwrap_or_default().to_owned();
    let (name, inviter, token) = (text(&found["name"]), text(&found["inviter"]), text(&invite["token"]));
    if let Err(Failure::Internal(error)) = mail::invite(&app, given, &name, &inviter, &token).await {
        tracing::error!("an invite was made but not sent: {error}");
    }
    answer(201, json!({ "data": invite }))
}

pub async fn invite_link(State(app): State<Shared>, User(user): User, Path(workspace): One, body: Json) -> Answer {
    need(&app, &workspace, user, "admin").await?;
    let body = body.fields(&ROLE)?;
    answer(201, json!({ "data": new_invite(&app, &workspace, LINK, &body["role"], user).await? }))
}

pub async fn accept_invite(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.fields(&TOKEN)?;
    const FIND: &str = "
        SELECT i.id, i.email = '__invite_link__' AS link, lower(i.email) = lower(u.email) AS mine
        FROM workspace_invites i LEFT JOIN users u ON u.id = $2 WHERE i.token = $1";
    let Some(invite) = app.db.one(FIND, params![body["token"].as_str(), user]).await? else {
        return fail(400, NO_INVITE);
    };
    if invite["link"] != true && invite["mine"] != true {
        return fail(403, "This invite was not sent to your email address");
    }
    // Links stay open for others. Someone who is a member already keeps their
    // role if it is the higher one, which comes first.
    const JOIN: &str = "
        WITH invite AS (
          UPDATE workspace_invites SET accepted_at = CASE WHEN email <> '__invite_link__' THEN now() END
          WHERE id = $1 AND expires_at >= now() AND (accepted_at IS NULL OR email = '__invite_link__')
          RETURNING *
        )
        INSERT INTO workspace_members AS m (workspace_id, user_id, role, invited_by)
        SELECT workspace_id, $2, role::workspace_role, invited_by FROM invite
        ON CONFLICT (workspace_id, user_id) DO UPDATE SET role = least(m.role, excluded.role)
        RETURNING *";
    let id = invite["id"].as_str();
    let Some(member) = app.db.one(JOIN, params![id, user]).await? else { return fail(400, NO_INVITE) };
    let invite = app.db.one("SELECT * FROM workspace_invites WHERE id = $1", params![id]).await?;
    data(json!({ "invite": invite, "member": member }))
}
