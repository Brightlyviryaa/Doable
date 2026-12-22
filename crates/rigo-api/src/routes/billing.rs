//! Plans, credits and paying for them. Without a key for Stripe, everything is
//! free: credits are given out and plans changed at once.

use std::{collections::HashMap, sync::LazyLock};

use axum::{
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, header},
};
use chrono::DateTime;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{admin_plans::usual, check_member, whole_number};
use crate::{
    Shared, credits,
    db::iso,
    http::{Answer, Failure, Json, PlatformAdmin, User, answer, data, fail, refuse},
    params,
    plans::{PLANS, limits},
    stripe::Stripe,
    zod::{Schema, object, one_of, uuid},
};

type Asked = Query<HashMap<String, String>>;

static SUBSCRIBE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("workspaceId", uuid()),
        ("planId", one_of(&["pro", "business"])),
        ("interval", one_of(&["monthly", "yearly"]).default("monthly")),
    ])
});
static PACKAGE: LazyLock<Schema> =
    LazyLock::new(|| object([("workspaceId", uuid()), ("packageId", one_of(&["small", "medium", "large", "xlarge"]))]));
static TOP_UP: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("workspaceId", uuid()),
        ("credits", Schema::Number { whole: true, min: Some(10.0), max: Some(10_000.0) }),
    ])
});

/// The credits, the price in cents, and credits on top.
const PACKAGES: [(&str, i64, i64, i64); 4] =
    [("small", 100, 500, 0), ("medium", 500, 2000, 50), ("large", 1500, 5000, 250), ("xlarge", 5000, 15_000, 1000)];
const CENTS_PER_CREDIT: i64 = 5;

pub async fn plans() -> Answer {
    let plan = |id: &str| {
        let (name, description, monthly, yearly, storage, features): (_, _, Option<i64>, _, _, &[&str]) = match id {
            "pro" => (
                "Pro",
                "For professionals and small teams",
                Some(25),
                Some(240),
                Some(25_600),
                &[
                    "25 projects",
                    "50 daily AI credits",
                    "500 monthly AI credits",
                    "Custom domains",
                    "Analytics",
                    "5 team members",
                ],
            ),
            "business" => (
                "Business",
                "For growing teams and organizations",
                Some(50),
                Some(480),
                Some(102_400),
                &[
                    "100 projects",
                    "200 daily AI credits",
                    "3,000 monthly AI credits",
                    "Custom domains",
                    "Advanced analytics",
                    "25 team members",
                    "Priority support",
                ],
            ),
            "enterprise" => (
                "Enterprise",
                "For large organizations with custom needs",
                None,
                None,
                None,
                &[
                    "Unlimited projects",
                    "Unlimited AI credits",
                    "Custom domains",
                    "Enterprise analytics",
                    "Unlimited team members",
                    "Priority support",
                    "SLA & dedicated CSM",
                ],
            ),
            _ => (
                "Free",
                "For personal projects and experimentation",
                Some(0),
                Some(0),
                Some(512),
                &["3 projects", "5 daily AI credits", "Community support", "Doable subdomain"],
            ),
        };
        let limits = limits(id);
        json!({
            "id": id,
            "name": name,
            "description": description,
            "priceMonthly": monthly,
            "priceYearly": yearly,
            "priceCents": monthly.map(|price| price * 100),
            "contactSales": monthly.is_none(),
            "features": features,
            "dailyCredits": limits.daily_credits,
            "monthlyCredits": limits.monthly_credits,
            "maxProjects": limits.projects,
            "maxMembers": limits.members,
            "storageMb": storage,
        })
    };
    data(PLANS.iter().map(|id| plan(id)).collect::<Vec<_>>())
}

pub async fn packages() -> Answer {
    let packages = PACKAGES.map(|(id, credits, price, bonus)| {
        json!({ "id": id, "credits": credits, "priceCents": price, "bonus": bonus })
    });
    data(packages.to_vec())
}

/// The workspace that is asked about, for its members.
async fn workspace<'a>(app: &Shared, asked: &'a Asked, user: Uuid, missing: &str) -> Result<&'a str, Failure> {
    let Some(workspace) = asked.get("workspaceId").filter(|id| !id.is_empty()) else { return fail(400, missing) };
    check_member(app, workspace, user).await?;
    Ok(workspace)
}

/// The same from a body, which may be missing.
async fn named(app: &Shared, body: Json, user: Uuid) -> Result<String, Failure> {
    let body = body.value().unwrap_or_default();
    let Some(workspace) = body["workspaceId"].as_str().filter(|id| !id.is_empty()) else {
        return fail(400, "workspaceId required");
    };
    check_member(app, workspace, user).await?;
    Ok(workspace.to_owned())
}

const PARAM: &str = "workspaceId query param required";
const MISSING: &str = "workspaceId required";

pub async fn balance(State(app): State<Shared>, User(user): User, asked: Asked) -> Answer {
    let workspace = workspace(&app, &asked, user, PARAM).await?;
    let balance = credits::balance(&app.db, &user.to_string(), workspace).await?;
    data(json!({
        "dailyRemaining": balance["daily_remaining"],
        "dailyMax": balance["daily_total"],
        "monthlyRemaining": balance["monthly_remaining"],
        "monthlyMax": balance["monthly_total"],
        "topupRemaining": balance["rollover_credits"],
        "planUnlimited": balance["plan_type"] == "enterprise",
        "planType": balance["plan_type"],
    }))
}

pub async fn read_credits(State(app): State<Shared>, User(user): User, asked: Asked) -> Answer {
    let workspace = workspace(&app, &asked, user, PARAM).await?;
    data(credits::balance(&app.db, &user.to_string(), workspace).await?)
}

/// What the user spent, for each day too.
pub async fn spent(State(app): State<Shared>, User(user): User, asked: Asked) -> Answer {
    macro_rules! recent {
        () => {
            " FROM credit_usage_log WHERE user_id = $1 AND workspace_id = $2
               AND created_at >= now() - $3 * interval '1 day'"
        };
    }
    const ROWS: &str = concat!("SELECT *", recent!(), " ORDER BY created_at DESC, id LIMIT 100");
    const DAYS: &str = concat!(
        "SELECT to_char(created_at, 'YYYY-MM-DD') AS date, sum(credits_consumed)::int AS total, count(*)::int AS rows",
        recent!(), " GROUP BY 1 ORDER BY 1 DESC"
    );
    let workspace = workspace(&app, &asked, user, PARAM).await?;
    let days = asked.get("days").map_or(Some(30), |days| whole_number(days));
    let Some(days) = days.filter(|days| (0..=36_500).contains(days)) else {
        return data(json!({ "rows": [], "total": 0, "dailyBreakdown": [] }));
    };
    let rows = app.db.all(ROWS, params![user, workspace, days]).await?;
    let mut days = app.db.all(DAYS, params![user, workspace, days]).await?;
    let count = |day: &mut Value| day.as_object_mut()?.remove("rows")?.as_i64();
    let total: i64 = days.iter_mut().filter_map(count).sum();
    data(json!({ "rows": rows, "total": total, "dailyBreakdown": days }))
}

/// What a workspace spent in the last 30 days: the one that is asked about, or
/// the one of the user that changed last.
pub async fn usage(State(app): State<Shared>, User(user): User, asked: Asked) -> Answer {
    macro_rules! recent {
        () => {
            " FROM credit_usage_log WHERE workspace_id = $1 AND created_at >= now() - interval '30 days'"
        };
    }
    const TOTAL: &str = concat!("SELECT count(*)::int AS total", recent!());
    const PAGE: &str = concat!("SELECT *", recent!(), " ORDER BY created_at DESC, id LIMIT $2 OFFSET $3");
    const LATEST: &str = "
        SELECT w.id FROM workspaces w JOIN workspace_members m ON m.workspace_id = w.id
        WHERE m.user_id = $1 ORDER BY w.updated_at DESC LIMIT 1";
    let number = |name: &str, usual| {
        let given = asked.get(name).and_then(|text| whole_number(text)).filter(|number| *number != 0);
        given.unwrap_or(usual).clamp(1, i32::MAX.into())
    };
    let (page, size) = (number("page", 1), number("pageSize", 20).min(100));
    let workspace = if asked.get("workspaceId").is_some_and(|id| !id.is_empty()) {
        Some(workspace(&app, &asked, user, PARAM).await?.to_owned())
    } else {
        let latest = app.db.one(LATEST, params![user]).await?;
        latest.and_then(|workspace| workspace["id"].as_str().map(str::to_owned))
    };
    let total = app.db.one(TOTAL, params![workspace.as_ref()]).await?.unwrap_or_default();
    let total = total["total"].as_i64().unwrap_or_default();
    let rows = app.db.all(PAGE, params![workspace.as_ref(), size, (page - 1) * size]).await?;
    let pages = (total + size - 1) / size;
    let pagination = json!({ "total": total, "page": page, "pageSize": size, "totalPages": pages });
    answer(200, json!({ "data": rows, "pagination": pagination }))
}

/// Stripe keeps them, and shows them in its portal.
pub async fn invoices(State(app): State<Shared>, User(user): User, asked: Asked) -> Answer {
    workspace(&app, &asked, user, PARAM).await?;
    data(json!([]))
}

pub async fn purchases(State(app): State<Shared>, User(user): User, asked: Asked) -> Answer {
    let workspace = workspace(&app, &asked, user, MISSING).await?;
    let number = |name: &str| asked.get(name).and_then(|text| whole_number(text)).unwrap_or_default();
    let limit = Some(number("limit")).filter(|limit| *limit != 0).unwrap_or(50).clamp(1, 200);
    let offset = number("offset").max(0);
    const QUERY: &str = "
        SELECT id, workspace_id, amount AS credits, type AS transaction_type, description AS stripe_session_id,
          created_at
        FROM credit_transactions WHERE workspace_id = $1 AND type = 'top_up'
        ORDER BY created_at DESC, id LIMIT $2 OFFSET $3";
    let rows = app.db.all(QUERY, params![workspace, limit, offset]).await?;
    answer(200, json!({ "total": rows.len(), "data": rows, "limit": limit, "offset": offset }))
}

pub async fn subscription(State(app): State<Shared>, User(user): User, asked: Asked) -> Answer {
    let workspace = workspace(&app, &asked, user, MISSING).await?;
    const QUERY: &str = "
        SELECT w.plan, s.status, s.stripe_subscription_id, s.current_period_end, s.cancel_at
        FROM workspaces w LEFT JOIN subscriptions s ON s.workspace_id = w.id WHERE w.id = $1";
    let found = app.db.one(QUERY, params![workspace]).await?.unwrap_or_default();
    let subscribed = !found["stripe_subscription_id"].is_null();
    data(json!({
        "plan": found["plan"],
        "status": if subscribed { found["status"].clone() } else { "none".into() },
        "stripeSubscriptionId": found["stripe_subscription_id"],
        "currentPeriodEnd": found["current_period_end"],
        "cancelAtPeriodEnd": !found["cancel_at"].is_null(),
        "mode": if app.stripe.is_some() { "stripe" } else { "bypass" },
    }))
}

async fn plan_of(app: &Shared, workspace: &str) -> Result<String, Failure> {
    let found = app.db.one("SELECT plan FROM workspaces WHERE id = $1", params![workspace]).await?;
    Ok(found.as_ref().and_then(|found| found["plan"].as_str()).unwrap_or("free").to_owned())
}

pub async fn read_limits(State(app): State<Shared>, User(user): User, asked: Asked) -> Answer {
    let workspace = workspace(&app, &asked, user, MISSING).await?;
    let plan = plan_of(&app, workspace).await?;
    data(json!({ "limits": usual(&plan), "plan": plan }))
}

// Paying

fn checked(body: Json, schema: &Schema) -> Result<Value, Failure> {
    schema.parse(&body.value()?).or_else(|issues| {
        refuse(400, json!({ "error": "Invalid request", "details": crate::zod::by_field(&issues) }))
    })
}

fn stripe(app: &Shared) -> Result<&Stripe, Failure> {
    app.stripe.as_ref().map_or_else(
        || {
            let message = "Billing portal unavailable in bypass mode";
            refuse(503, json!({ "error": "stripe_disabled", "message": message }))
        },
        Ok,
    )
}

/// Where the user came from, to send them back to afterwards.
fn site<'a>(app: &Shared, headers: &'a HeaderMap) -> &'a str {
    let origin = headers.get(header::ORIGIN).and_then(|origin| origin.to_str().ok());
    origin.filter(|origin| app.cors.allows(origin)).unwrap_or("http://localhost:3000")
}

/// Who pays for the workspace, according to Stripe.
async fn customer(app: &Shared, stripe: &Stripe, workspace: &str, user: Uuid) -> Result<String, Failure> {
    const KNOWN: &str = "SELECT stripe_customer_id AS id FROM subscriptions WHERE workspace_id = $1";
    let mut found = app.db.one(KNOWN, params![workspace]).await?;
    if found.is_none() {
        let email = app.db.one("SELECT email FROM users WHERE id = $1", params![user]).await?.unwrap_or_default();
        let email = email["email"].as_str().unwrap_or_default();
        let form = [("email", email), ("metadata[workspaceId]", workspace)];
        found = stripe.send(Method::POST, "customers", &form).await?;
    }
    let id = found.as_ref().and_then(|customer| customer["id"].as_str());
    Ok(id.ok_or("Stripe made no customer")?.to_owned())
}

/// Makes a page of Stripe's, and tells where it is.
async fn page(stripe: &Stripe, path: &str, form: &[(&str, &str)]) -> Result<Value, Failure> {
    let mut page = stripe.send(Method::POST, path, form).await?.ok_or("Stripe made no page")?;
    Ok(page["url"].take())
}

pub async fn subscribe(State(app): State<Shared>, User(user): User, headers: HeaderMap, body: Json) -> Answer {
    let body = checked(body, &SUBSCRIBE)?;
    let [workspace, plan, interval] =
        ["workspaceId", "planId", "interval"].map(|name| body[name].as_str().unwrap_or_default());
    check_member(&app, workspace, user).await?;
    let Some((stripe, price)) = app.stripe.as_ref().and_then(|stripe| Some((stripe, stripe.price(plan, interval)?)))
    else {
        return fail(400, "Price not configured for this plan");
    };
    let customer = customer(&app, stripe, workspace, user).await?;
    let site = site(&app, &headers);
    let form = [
        ("customer", &*customer),
        ("mode", "subscription"),
        ("line_items[0][price]", price),
        ("line_items[0][quantity]", "1"),
        ("success_url", &format!("{site}/billing?success=true")),
        ("cancel_url", &format!("{site}/billing?canceled=true")),
        ("metadata[workspaceId]", workspace),
        ("subscription_data[metadata][workspaceId]", workspace),
    ];
    data(json!({ "url": page(stripe, "checkout/sessions", &form).await? }))
}

async fn buy(
    app: &Shared,
    stripe: &Stripe,
    headers: &HeaderMap,
    (workspace, user): (&str, Uuid),
    (credits, cents): (i64, i64),
) -> Result<Value, Failure> {
    let customer = customer(app, stripe, workspace, user).await?;
    let site = site(app, headers);
    let credits = credits.to_string();
    let form = [
        ("customer", &*customer),
        ("mode", "payment"),
        ("line_items[0][price_data][currency]", "usd"),
        ("line_items[0][price_data][product_data][name]", &format!("{credits} AI Credits")),
        ("line_items[0][price_data][product_data][description]", "One-time credit top-up for Doable"),
        ("line_items[0][price_data][unit_amount]", &cents.to_string()),
        ("line_items[0][quantity]", "1"),
        ("success_url", &format!("{site}/billing?topup=success")),
        ("cancel_url", &format!("{site}/billing?topup=canceled")),
        ("metadata[workspaceId]", workspace),
        ("metadata[credits]", &credits),
        ("metadata[type]", "top_up"),
    ];
    page(stripe, "checkout/sessions", &form).await
}

pub async fn top_up(State(app): State<Shared>, User(user): User, headers: HeaderMap, body: Json) -> Answer {
    let body = checked(body, &TOP_UP)?;
    let workspace = body["workspaceId"].as_str().unwrap_or_default();
    check_member(&app, workspace, user).await?;
    let credits = body["credits"].as_i64().unwrap_or_default();
    let price = (credits, credits * CENTS_PER_CREDIT);
    data(json!({ "url": buy(&app, stripe(&app)?, &headers, (workspace, user), price).await? }))
}

pub async fn buy_package(State(app): State<Shared>, User(user): User, headers: HeaderMap, body: Json) -> Answer {
    let body = checked(body, &PACKAGE)?;
    let workspace = body["workspaceId"].as_str().unwrap_or_default();
    check_member(&app, workspace, user).await?;
    let Some((id, credits, price, bonus)) = PACKAGES.into_iter().find(|package| body["packageId"] == package.0) else {
        return fail(400, "Unknown packageId");
    };
    let credits = credits + bonus;
    if let Some(stripe) = &app.stripe {
        let url = buy(&app, stripe, &headers, (workspace, user), (credits, price)).await?;
        return data(json!({ "mode": "stripe", "url": url, "packageId": id }));
    }
    add_credits(&app, workspace, credits).await?;
    data(json!({
        "mode": "bypass", "granted": credits, "packageId": id, "transactionType": "topup_grant_bypass",
    }))
}

pub async fn portal(State(app): State<Shared>, User(user): User, headers: HeaderMap, body: Json) -> Answer {
    let stripe = stripe(&app)?;
    let workspace = named(&app, body, user).await?;
    const QUERY: &str = "SELECT stripe_customer_id AS id FROM subscriptions WHERE workspace_id = $1";
    let found = app.db.one(QUERY, params![&workspace]).await?.unwrap_or_default();
    let Some(customer) = found["id"].as_str().filter(|id| !id.is_empty()) else {
        return fail(404, "No billing account found");
    };
    let back = format!("{}/billing", site(&app, &headers));
    let form = [("customer", customer), ("return_url", &back)];
    data(json!({ "url": page(stripe, "billing_portal/sessions", &form).await? }))
}

pub async fn cancel(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let workspace = named(&app, body, user).await?;
    let Some(stripe) = &app.stripe else {
        set_plan(&app, &workspace, "free").await?;
        return data(json!({ "cancelled": true, "mode": "bypass" }));
    };
    const QUERY: &str = "
        SELECT stripe_subscription_id AS id FROM subscriptions WHERE workspace_id = $1 AND status <> 'canceled'";
    let found = app.db.one(QUERY, params![&workspace]).await?.unwrap_or_default();
    let Some(id) = found["id"].as_str() else { return fail(404, "No active subscription") };
    // Stripe then tells that it ended.
    match stripe.send(Method::DELETE, &format!("subscriptions/{id}"), &[]).await? {
        Some(_) => data(json!({ "cancelled": true })),
        None => fail(404, "No active subscription"),
    }
}

/// Credits that do not end with the day or month, for everyone in a workspace.
async fn add_credits(app: &Shared, workspace: &str, credits: i64) -> Result<(), Failure> {
    const QUERY: &str = "
        UPDATE credit_balances SET
          rollover_credits = least(greatest(rollover_credits::bigint + $2, 0), 2147483647)
        WHERE workspace_id = $1";
    app.db.all(QUERY, params![workspace, credits]).await?;
    Ok(())
}

async fn set_plan(app: &Shared, workspace: &str, plan: &str) -> Result<(), Failure> {
    const QUERY: &str = "
        WITH balances AS (
          UPDATE credit_balances SET daily_credits = $3, monthly_credits = $4, plan_type = $2::text WHERE workspace_id = $1
        )
        UPDATE workspaces SET plan = $2::text::workspace_plan, updated_at = now() WHERE id = $1";
    let [daily, monthly] = limits(plan).credits();
    app.db.all(QUERY, params![workspace, plan, daily, monthly]).await?;
    Ok(())
}

async fn change_credits(app: &Shared, body: Json, sign: i64) -> Result<(String, i64), Failure> {
    let body = body.value().unwrap_or_default();
    let credits = body["credits"].as_i64().filter(|credits| (1..=i32::MAX.into()).contains(credits));
    let (Some(workspace), Some(credits)) = (body["workspaceId"].as_str().filter(|id| !id.is_empty()), credits) else {
        return fail(400, "workspaceId and positive credits required");
    };
    if !crate::zod::is_uuid(workspace) {
        return fail(404, "Workspace not found");
    }
    add_credits(app, workspace, sign * credits).await?;
    Ok((workspace.to_owned(), credits))
}

pub async fn grant(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, body: Json) -> Answer {
    let (workspace, credits) = change_credits(&app, body, 1).await?;
    data(json!({ "granted": credits, "workspaceId": workspace }))
}

pub async fn revoke(State(app): State<Shared>, PlatformAdmin(_): PlatformAdmin, body: Json) -> Answer {
    let (workspace, credits) = change_credits(&app, body, -1).await?;
    data(json!({ "revoked": credits, "workspaceId": workspace }))
}

/// What Stripe tells us. It sends an event again until it is answered with a
/// success, and sometimes after that.
pub async fn webhook(State(app): State<Shared>, headers: HeaderMap, body: Bytes) -> Answer {
    let Some(stripe) = &app.stripe else {
        return answer(200, json!({ "received": true, "mode": "bypass", "skipped": true }));
    };
    let Some(signature) = headers.get("stripe-signature").and_then(|header| header.to_str().ok()) else {
        return fail(400, "Missing stripe-signature header");
    };
    if !stripe.signed(signature, &body) {
        return fail(400, "Webhook verification failed");
    }
    let event: Value = serde_json::from_slice(&body)?;
    let object = &event["data"]["object"];
    // Not everything in the account at Stripe is ours.
    if let Some(workspace) = object["metadata"]["workspaceId"].as_str().filter(|id| crate::zod::is_uuid(id)) {
        match event["type"].as_str().unwrap_or_default() {
            "checkout.session.completed" | "checkout.session.async_payment_succeeded" => {
                paid(&app, workspace, object).await?;
            }
            "customer.subscription.created" | "customer.subscription.updated" => {
                subscribed(&app, stripe, workspace, object, false).await?;
            }
            "customer.subscription.deleted" => subscribed(&app, stripe, workspace, object, true).await?,
            _ => {}
        }
    }
    answer(200, json!({ "received": true }))
}

/// Gives out credits once for each payment.
async fn paid(app: &Shared, workspace: &str, session: &Value) -> Result<(), Failure> {
    let credits = session["metadata"]["credits"].as_str().and_then(whole_number).filter(|credits| *credits > 0);
    // Some ways to pay take days.
    let paid = session["payment_status"] == "paid";
    let (true, true, Some(credits)) = (paid, session["metadata"]["type"] == "top_up", credits) else { return Ok(()) };
    const QUERY: &str = "
        WITH purchase AS (
          INSERT INTO credit_transactions (workspace_id, amount, type, description)
          SELECT id, $2, 'top_up', $3 FROM workspaces WHERE id = $1
          ON CONFLICT (description) WHERE type = 'top_up' DO NOTHING
          RETURNING workspace_id, amount
        )
        UPDATE credit_balances SET rollover_credits = rollover_credits + amount
        FROM purchase WHERE purchase.workspace_id = credit_balances.workspace_id";
    app.db.all(QUERY, params![workspace, credits, session["id"].as_str()]).await?;
    Ok(())
}

async fn subscribed(app: &Shared, stripe: &Stripe, workspace: &str, sent: &Value, ended: bool) -> Result<(), Failure> {
    let item = &sent["items"]["data"][0];
    let plan = item["price"]["id"].as_str().and_then(|price| stripe.plan(price));
    let status = match sent["status"].as_str() {
        _ if ended => "canceled",
        Some(status @ ("active" | "trialing" | "past_due" | "paused" | "incomplete")) => status,
        Some("unpaid") => "past_due",
        _ => "canceled",
    };
    // Whoever has not paid yet does not get the plan yet.
    let valid = matches!(status, "active" | "trialing" | "past_due") && sent["status"] != "unpaid";
    let plan = if valid { plan } else { Some("free") };
    let time = |value: &Value| value.as_i64().and_then(|time| DateTime::from_timestamp(time, 0)).map(iso);
    // Where older versions of Stripe's API have it.
    let period = |name: &str| time(&item[name]).or_else(|| time(&sent[name]));
    const QUERY: &str = "
        INSERT INTO subscriptions (workspace_id, stripe_customer_id, stripe_subscription_id, plan, status,
          current_period_start, current_period_end, cancel_at, canceled_at)
        SELECT id, $2, $3, $4, $5, $6, $7, $8, $9 FROM workspaces WHERE id = $1
        ON CONFLICT (workspace_id) DO UPDATE SET
          stripe_customer_id = excluded.stripe_customer_id, stripe_subscription_id = excluded.stripe_subscription_id,
          plan = excluded.plan, status = excluded.status, current_period_start = excluded.current_period_start,
          current_period_end = excluded.current_period_end, cancel_at = excluded.cancel_at,
          canceled_at = excluded.canceled_at
        -- An old subscription that ends does not end the one after it.
        WHERE excluded.status <> 'canceled'
          OR subscriptions.stripe_subscription_id IS NOT DISTINCT FROM excluded.stripe_subscription_id
        RETURNING id";
    let values = params![
        workspace,
        sent["customer"].as_str(),
        sent["id"].as_str(),
        plan.unwrap_or("free"),
        status,
        period("current_period_start"),
        period("current_period_end"),
        time(&sent["cancel_at"]),
        time(&sent["canceled_at"]),
    ];
    if app.db.one(QUERY, values).await?.is_some()
        && let Some(plan) = plan
    {
        set_plan(app, workspace, plan).await?;
    }
    Ok(())
}
