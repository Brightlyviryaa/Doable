//! For admins of the platform: which service sends email, and what is in the
//! queue.

use std::{collections::HashMap, sync::LazyLock};

use axum::{
    extract::{Path, Query, State},
    response::{IntoResponse, Redirect},
};
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

use super::whole_number;
use crate::{
    Shared,
    db::iso,
    http::{Answer, Failure, Json, PlatformAdmin, answer, data, fail},
    mail, params,
    zod::{Rule, Schema, is_email, object, text},
};

type Asked = Query<HashMap<String, String>>;
type One = Path<String>;

const STATES: [&str; 5] = ["pending", "processing", "sent", "failed", "dead"];

/// An address, or `Name <address>`.
fn is_sender(text: &str) -> bool {
    is_email(text) || !text.starts_with('<') && mail::mailbox(text).is_ok_and(|mailbox| mailbox.name.is_some())
}

static CONFIG: LazyLock<Schema> = LazyLock::new(|| {
    let kind = |credentials| {
        object([
            ("provider", text()),
            ("label", text().min(1).max(100)),
            ("fromAddress", text().rule(Rule::Pattern(is_sender, "Invalid email"))),
            ("credentials", credentials),
        ])
    };
    let port = Schema::Number { whole: false, min: None, max: None };
    let smtp = object([
        ("service", text().optional()),
        ("host", text().optional()),
        ("port", port.optional()),
        ("user", text().min(1)),
        ("pass", text().min(1)),
    ]);
    let google = object([
        ("clientId", text().min(1)),
        ("clientSecret", text().min(1)),
        ("refreshToken", text().min(1)),
        ("emailUser", text().rule(Rule::Pattern(is_email, "Invalid email")).optional()),
    ]);
    let resend = object([("apiKey", text().min(1))]);
    Schema::Tagged("provider", vec![("smtp", kind(smtp)), ("resend", kind(resend)), ("google", kind(google))])
});

/// Enough to tell which one it is.
fn masked(secret: &str) -> String {
    let secret: Vec<_> = secret.chars().collect();
    let count = secret.len();
    if count <= 8 {
        return "●".repeat(count);
    }
    let [start, end] = [&secret[..4], &secret[count - 2..]].map(String::from_iter);
    format!("{start}{}{end}", "●".repeat((count - 6).min(20)))
}

pub async fn read(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    const QUERY: &str = "
        SELECT id, provider, label, from_address, is_active, verified, last_verified_at, last_error, configured_by,
          created_at, updated_at, pgp_sym_decrypt(credentials_encrypted, $1) AS credentials
        FROM email_config WHERE is_active LIMIT 1";
    let Some(mut config) = app.db.one(QUERY, params![&app.vault.passphrase]).await? else {
        return data(Value::Null);
    };
    let mut secrets: Value = serde_json::from_str(config["credentials"].as_str().unwrap_or_default())?;
    for value in secrets.as_object_mut().into_iter().flat_map(|secrets| secrets.values_mut()) {
        if let Some(secret) = value.as_str() {
            *value = masked(secret).into();
        }
    }
    config["credentials"] = secrets;
    data(config)
}

/// Uses this service from now on.
async fn save(
    app: &Shared,
    admin: Uuid,
    [kind, label, from]: [&str; 3],
    secrets: &Value,
    works: bool,
) -> Result<String, Failure> {
    const STOP: &str = "UPDATE email_config SET is_active = false, updated_at = now() WHERE is_active";
    const QUERY: &str = "
        INSERT INTO email_config (provider, label, from_address, credentials_encrypted, configured_by, verified)
        VALUES ($1, $2, $3, pgp_sym_encrypt($4, $5), $6, $7) RETURNING id::text";
    let mut client = app.db.pool().get().await?;
    let transaction = client.transaction().await?;
    transaction.execute(STOP, &[]).await?;
    let secrets = secrets.to_string();
    let row = transaction
        .query_one(QUERY, &[&kind, &label, &from, &secrets, &app.vault.passphrase, &admin, &works])
        .await?;
    transaction.commit().await?;
    Ok(row.get(0))
}

pub async fn write(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin, body: Json) -> Answer {
    let body = body.fields(&CONFIG)?;
    let given = ["provider", "label", "fromAddress"].map(|name| body[name].as_str().unwrap_or_default());
    let id = save(&app, me, given, &body["credentials"], false).await?;
    let [provider, label, from] = given;
    answer(201, json!({ "data": { "id": id, "provider": provider, "label": label, "fromAddress": from } }))
}

/// Back to what the environment says.
pub async fn remove(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    app.db.all("UPDATE email_config SET is_active = false, updated_at = now() WHERE is_active", &[]).await?;
    answer(200, json!({ "success": true }))
}

pub async fn test(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin) -> Answer {
    let html = format!(
        r#"
      <div style="font-family: sans-serif; max-width: 480px; margin: 0 auto; padding: 32px;">
        <h2 style="color: #6366f1; margin-bottom: 16px;">Email is working!</h2>
        <p style="color: #374151; line-height: 1.6;">
          This test email confirms that your email provider is correctly configured.
        </p>
        <p style="color: #6b7280; font-size: 13px; margin-top: 24px;">
          Sent at {} from Doable.
        </p>
      </div>
    "#,
        iso(Utc::now())
    );
    let me = app.db.one("SELECT email FROM users WHERE id = $1", params![me]).await?.unwrap_or_default();
    mail::enqueue(&app, me["email"].as_str().unwrap_or_default(), "Doable — Test Email", &html, None).await?;
    answer(200, json!({ "success": true }))
}

pub async fn verify(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let Some(works) = mail::check(&app).await? else {
        return answer(200, json!({ "verified": false, "error": "No email provider configured" }));
    };
    const QUERY: &str = "
        UPDATE email_config SET verified = $1, last_verified_at = now(), updated_at = now(),
          last_error = CASE WHEN NOT $1 THEN 'Verification failed' END
        WHERE is_active";
    app.db.all(QUERY, params![works]).await?;
    answer(200, json!({ "verified": works }))
}

pub async fn stats(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin) -> Answer {
    let rows = app.db.all("SELECT status, count(*)::int AS count FROM email_queue GROUP BY status", &[]).await?;
    let count = |state: &str| {
        let row = rows.iter().find(|row| row["status"] == state);
        (state.to_owned(), row.map_or(0.into(), |row| row["count"].clone()))
    };
    data(Value::Object(STATES.map(count).into_iter().collect()))
}

pub async fn queue(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, asked: Asked) -> Answer {
    let number = |name: &str| asked.get(name).and_then(|text| whole_number(text));
    let page = number("page").unwrap_or(1).clamp(1, 1_000_000);
    let limit = number("limit").unwrap_or(25).clamp(1, 100);
    let state = asked.get("status").map(String::as_str).filter(|state| STATES.contains(state));
    const QUERY: &str = "
        SELECT id, to_address, subject, status, attempts, max_attempts, last_error, from_address, template,
          created_at, sent_at, next_retry_at, updated_at
        FROM email_queue WHERE $1::text IS NULL OR status = $1 ORDER BY created_at DESC, id LIMIT $2 OFFSET $3";
    const TOTAL: &str = "SELECT count(*)::int AS total FROM email_queue WHERE $1::text IS NULL OR status = $1";
    let letters = app.db.all(QUERY, params![state, limit, (page - 1) * limit]).await?;
    let total = app.db.one(TOTAL, params![state]).await?.unwrap_or_default();
    answer(200, json!({ "data": letters, "pagination": { "page": page, "limit": limit, "total": total["total"] } }))
}

pub async fn letter(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): One) -> Answer {
    const QUERY: &str = "
        SELECT id, to_address, subject, html, text_body, status, attempts, max_attempts, last_error, from_address,
          template, template_data, created_at, sent_at, next_retry_at, updated_at
        FROM email_queue WHERE id = $1";
    match app.db.one(QUERY, params![id.parse::<Uuid>().ok()]).await? {
        Some(letter) => data(letter),
        None => fail(404, "Not found"),
    }
}

pub async fn retry(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): One) -> Answer {
    // From the start: one that was given up has no attempts left.
    const QUERY: &str = "
        UPDATE email_queue SET status = 'pending', attempts = 0, next_retry_at = now(), updated_at = now()
        WHERE id = $1 AND status IN ('failed', 'dead') RETURNING id";
    match app.db.one(QUERY, params![id.parse::<Uuid>().ok()]).await? {
        Some(_) => answer(200, json!({ "success": true })),
        None => fail(404, "Not found or not retryable"),
    }
}

pub async fn retry_all(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, asked: Asked) -> Answer {
    let state = asked.get("status").map_or("failed", String::as_str);
    if !["failed", "dead"].contains(&state) {
        return fail(400, "Can only retry 'failed' or 'dead' emails");
    }
    const QUERY: &str = "
        WITH changed AS (
          UPDATE email_queue SET status = 'pending', attempts = 0, next_retry_at = now(), updated_at = now()
          WHERE status = $1 RETURNING 1
        ) SELECT count(*)::int AS count FROM changed";
    let changed = app.db.one(QUERY, params![state]).await?.unwrap_or_default();
    answer(200, json!({ "success": true, "count": changed["count"] }))
}

pub async fn delete(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, Path(id): One) -> Answer {
    const QUERY: &str = "DELETE FROM email_queue WHERE id = $1 RETURNING id";
    match app.db.one(QUERY, params![id.parse::<Uuid>().ok()]).await? {
        Some(_) => answer(200, json!({ "success": true })),
        None => fail(404, "Not found"),
    }
}

pub async fn purge(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, asked: Asked) -> Answer {
    let state = asked.get("status").map(String::as_str).filter(|state| ["sent", "dead", "failed"].contains(state));
    let Some(state) = state else { return fail(400, "Specify ?status=sent|dead|failed") };
    const QUERY: &str = "
        WITH gone AS (DELETE FROM email_queue WHERE status = $1 RETURNING 1) SELECT count(*)::int AS count FROM gone";
    let gone = app.db.one(QUERY, params![state]).await?.unwrap_or_default();
    answer(200, json!({ "success": true, "count": gone["count"] }))
}

pub async fn ask_google(State(app): State<Shared>, PlatformAdmin(me): PlatformAdmin) -> Answer {
    match app.mail.consent(me) {
        Some(url) => answer(200, json!({ "url": url })),
        None => fail(400, "GOOGLE_CLIENT_ID not configured in environment"),
    }
}

/// The browser comes here from Google, so without a token. What it was sent
/// there with says who it is.
pub async fn from_google(State(app): State<Shared>, asked: Asked) -> Answer {
    if let Some(error) = asked.get("error") {
        return fail(400, &format!("Google OAuth denied: {error}"));
    }
    let given = |name: &str| asked.get(name).filter(|value| !value.is_empty());
    let Some((code, state)) = given("code").zip(given("state")) else {
        return fail(400, "Missing authorization code");
    };
    let Some(admin) = app.mail.who_asked(state) else { return fail(400, "Invalid or expired state") };
    const QUERY: &str = "SELECT id FROM users WHERE id = $1 AND is_platform_admin";
    if app.db.one(QUERY, params![admin]).await?.is_none() {
        return fail(403, "Platform admin access required");
    }
    let (address, secrets) = app.mail.connect(code).await?;
    let given = [&format!("Gmail ({address})"), &format!("Doable <{address}>")];
    save(&app, admin, ["google", given[0], given[1]], &secrets, true).await?;
    Ok(Redirect::to(&format!("{}/admin?tab=email&gmail=connected", app.mail.site)).into_response())
}

#[cfg(test)]
mod tests {
    use super::masked;

    #[test]
    fn secrets_are_masked() {
        assert_eq!(masked("12345678"), "●●●●●●●●");
        assert_eq!(masked("123456789"), "1234●●●89");
        assert_eq!(masked(&"é".repeat(50)), format!("éééé{}éé", "●".repeat(20)));
    }
}
