//! Credits of a user in a workspace: some for each day, some for each month, and
//! what was left over.

use rigo_common::db::Error;
use serde_json::{Value, json};

use crate::{db::Db, params, plans::limits};

macro_rules! columns {
    () => {
        "daily_credits, daily_credits_used, daily_reset_at, monthly_credits, monthly_credits_used,
         monthly_reset_at, rollover_credits, plan_type"
    };
}

/// What is left, after making the row or starting a new day or month if needed.
pub async fn balance(db: &Db, user: &str, workspace: &str) -> Result<Value, Error> {
    const READ: &str = concat!(
        "SELECT ", columns!(), ", daily_reset_at <= now() OR monthly_reset_at <= now() AS due
         FROM credit_balances WHERE user_id = $1 AND workspace_id = $2"
    );
    const RESET: &str = concat!(
        "UPDATE credit_balances SET
           daily_credits_used = CASE WHEN daily_reset_at <= now() THEN 0 ELSE daily_credits_used END,
           daily_reset_at = CASE WHEN daily_reset_at <= now() THEN now() + interval '1 day' ELSE daily_reset_at END,
           monthly_credits_used = CASE WHEN monthly_reset_at <= now() THEN 0 ELSE monthly_credits_used END,
           monthly_reset_at = CASE WHEN monthly_reset_at <= now()
             THEN date_trunc('month', now()) + interval '1 month' ELSE monthly_reset_at END
         WHERE user_id = $1 AND workspace_id = $2 RETURNING ", columns!()
    );
    const MAKE: &str = concat!(
        "INSERT INTO credit_balances (user_id, workspace_id, daily_credits, monthly_credits, plan_type,
           daily_reset_at, monthly_reset_at)
         VALUES ($1, $2, $3, $4, $5, now() + interval '1 day', date_trunc('month', now()) + interval '1 month')
         ON CONFLICT (user_id, workspace_id) DO UPDATE SET plan_type = excluded.plan_type
         RETURNING ", columns!()
    );
    let row = match db.one(READ, params![user, workspace]).await? {
        Some(row) if row["due"] == true => db.one(RESET, params![user, workspace]).await?,
        Some(row) => Some(row),
        None => {
            let found = db.one("SELECT plan FROM workspaces WHERE id = $1", params![workspace]).await?;
            let plan = found.as_ref().and_then(|row| row["plan"].as_str()).unwrap_or("free");
            let [daily, monthly] = limits(plan).credits();
            db.one(MAKE, params![user, workspace, daily, monthly, plan]).await?
        }
    };
    let row = row.unwrap_or_default();
    let number = |name: &str| row[name].as_i64().unwrap_or_default();
    let daily = (number("daily_credits") - number("daily_credits_used")).max(0);
    let monthly = (number("monthly_credits") - number("monthly_credits_used")).max(0);
    Ok(json!({
        "daily_remaining": daily,
        "daily_total": row["daily_credits"],
        "monthly_remaining": monthly,
        "monthly_total": row["monthly_credits"],
        "rollover_credits": row["rollover_credits"],
        "total_available": daily + monthly + number("rollover_credits"),
        "daily_reset_at": row["daily_reset_at"],
        "monthly_reset_at": row["monthly_reset_at"],
        "plan_type": row["plan_type"],
    }))
}

/// Takes some, first of the day, then of the month, then what was left over.
/// Whether there were enough.
pub async fn take(db: &Db, user: &str, workspace: &str, project: &str, count: i32, why: &str) -> Result<bool, Error> {
    // This starts a new day or month.
    balance(db, user, workspace).await?;
    const QUERY: &str = "
        WITH had AS (
          SELECT user_id, workspace_id, greatest(daily_credits::int8 - daily_credits_used, 0) AS daily,
            greatest(monthly_credits::int8 - monthly_credits_used, 0) AS monthly, rollover_credits::int8 AS rest
          FROM credit_balances WHERE user_id = $1 AND workspace_id = $2 FOR UPDATE
        ), taken AS (
          UPDATE credit_balances now SET
            daily_credits_used = daily_credits_used + least($4::int, daily),
            monthly_credits_used = monthly_credits_used + least($4::int - least($4::int, daily), monthly),
            rollover_credits = rollover_credits - greatest($4::int - daily - monthly, 0)
          FROM had WHERE now.user_id = had.user_id AND now.workspace_id = had.workspace_id
            AND daily + monthly + rest >= $4::int
          RETURNING now.user_id
        )
        INSERT INTO credit_usage_log (user_id, workspace_id, project_id, credits_consumed, action_type)
        SELECT $1, $2, $3, $4, $5 FROM taken RETURNING id";
    Ok(db.one(QUERY, params![user, workspace, project, count, why]).await?.is_some())
}
