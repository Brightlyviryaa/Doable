//! Visits of published sites: the script that reports them, the reports, and the
//! numbers for the project's dashboard.

use std::{
    collections::{HashMap, HashSet},
    env::var,
    net::SocketAddr,
    sync::LazyLock,
    time::{Duration, Instant},
};

use aws_lc_rs::digest::{SHA256, digest};
use axum::{
    body::Bytes,
    extract::{ConnectInfo, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use chrono::{TimeDelta, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::whole_number;
use crate::{
    Shared,
    db::{iso, json as document},
    http::{Answer, Failure, Json, User, data, empty, fail},
    params,
    rate::{Budget, Limiter},
    zod::{self, Any, Bool, Schema, count, list, object, text},
};

type One = Path<String>;
type Asked = Query<HashMap<String, String>>;

/// The same as in `services/api/src/analytics/tracker.ts`, which previews use.
const SCRIPT: &str = include_str!("../tracker.js");

/// Where browsers reach the API.
static URL: LazyLock<String> = LazyLock::new(|| {
    let site = || var("CORS_ORIGINS").ok().and_then(|sites| sites.split(',').next().map(str::to_owned));
    let port = || var("API_PORT").unwrap_or_else(|_| "4000".into());
    let site = || site().map(|site| site.strip_suffix('/').map(str::to_owned).unwrap_or(site));
    var("NEXT_PUBLIC_API_URL").ok().or_else(site).unwrap_or_else(|| format!("http://localhost:{}", port()))
});

/// Reports of each address.
static REPORTS: LazyLock<Limiter> = LazyLock::new(|| Limiter::new(100, Duration::from_secs(60)));

static EVENTS: LazyLock<Schema> = LazyLock::new(|| {
    let whole = || Schema::Number { whole: true, min: None, max: None };
    let event = object([
        ("projectId", text().min(1)),
        ("sessionId", text().min(1)),
        ("eventType", text().min(1).default("page_view")),
        ("path", text().default("/")),
        ("referrer", text().nullish()),
        ("userAgent", text().optional()),
        ("deviceType", text().optional()),
        ("browser", text().optional()),
        ("os", text().optional()),
        ("screenWidth", whole().optional()),
        ("screenHeight", whole().optional()),
        ("duration", count().optional()),
        ("eventData", Any.nullish()),
    ]);
    object([("events", list(event).min(1).max(50))])
});
static SETTINGS: LazyLock<Schema> = LazyLock::new(|| object([("enabled", Bool)]));

pub async fn script() -> impl IntoResponse {
    let headers =
        [(header::CONTENT_TYPE, "application/javascript"), (header::CACHE_CONTROL, "public, max-age=300, s-maxage=60")];
    (headers, tracker())
}

pub(crate) fn tracker() -> String {
    SCRIPT.replace("{{API_URL}}", &URL)
}

/// Which device, browser and system a browser says it is.
fn describe(agent: &str) -> [&'static str; 3] {
    let agent = agent.to_lowercase();
    let has = |names: &[&str]| names.iter().any(|name| agent.contains(name));
    let device = if has(&["tablet", "ipad", "playbook", "silk"]) {
        "tablet"
    } else if has(&["mobile", "iphone", "ipod", "blackberry"])
        || agent.split_once("windows").is_some_and(|(_, rest)| rest.contains("phone"))
    {
        "mobile"
    } else {
        "desktop"
    };
    let edge = ["edg/", "edge/", "edga/"].iter().any(|name| {
        agent.match_indices(name).any(|(at, _)| agent[at + name.len()..].starts_with(|c: char| c.is_ascii_digit()))
    });
    // Most say they are others too, so the order matters.
    let browser = match () {
        () if edge => "Edge",
        () if has(&["opr/", "opera"]) => "Opera",
        () if has(&["vivaldi"]) => "Vivaldi",
        () if has(&["brave"]) => "Brave",
        () if has(&["firefox", "fxios"]) => "Firefox",
        () if has(&["chromium"]) => "Chromium",
        () if has(&["crios", "chrome"]) => "Chrome",
        () if has(&["safari"]) => "Safari",
        () if has(&["msie", "trident"]) => "Internet Explorer",
        () => "Unknown",
    };
    let system = match () {
        () if has(&["iphone", "ipad", "ipod"]) => "iOS",
        () if has(&["android"]) => "Android",
        () if has(&["windows nt"]) => "Windows",
        () if has(&["macintosh", "mac os x"]) => "macOS",
        () if has(&["cros"]) => "Chrome OS",
        () if has(&["linux"]) => "Linux",
        () => "Unknown",
    };
    [device, browser, system]
}

/// Tells visitors of one day apart without keeping who they are.
fn visitor(address: &str, agent: &str) -> String {
    let day = Utc::now().format("%Y-%m-%d");
    let digest = digest(&SHA256, format!("{address}:{agent}:{day}").as_bytes());
    hex::encode(&digest.as_ref()[..8])
}

/// Anyone can report anything here, since it comes from the sites' visitors.
pub async fn track(
    State(app): State<Shared>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let given = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let forwarded = given("x-forwarded-for").and_then(|list| list.split(',').next()).map(str::trim);
    let address = forwarded.or(given("x-real-ip")).map_or_else(|| peer.ip().to_string(), str::to_owned);
    if let Budget::Spent(_) = REPORTS.take(address.clone(), Instant::now()) {
        return Ok(StatusCode::TOO_MANY_REQUESTS.into_response());
    }

    // Browsers send it as text, for which they need not ask first.
    let Ok(body) = serde_json::from_slice::<Value>(&body) else { return fail(400, "Invalid JSON") };
    let several = body["events"].is_array();
    let body = if several { body } else { json!({ "events": [body] }) };
    let events = EVENTS.parse(&body).ok().and_then(|mut body| body["events"].as_array_mut().map(std::mem::take));
    let sound = |event: &Value| event["eventData"].is_null() || event["eventData"].is_object();
    let Some(mut events) = events.filter(|events| events.iter().all(sound)) else {
        return fail(400, "Validation failed");
    };

    let projects: HashSet<_> = events.iter().filter_map(|event| event["projectId"].as_str()).collect();
    for project in projects {
        const QUERY: &str = "
            SELECT coalesce(s.enabled, true) AS enabled
            FROM projects p LEFT JOIN analytics_settings s ON s.project_id = p.id
            WHERE p.id = $1 AND p.deleted_at IS NULL";
        let found = app.db.one(QUERY, params![project.parse::<Uuid>().ok()]).await?;
        match found.map(|project| project["enabled"] == true) {
            Some(true) => {}
            Some(false) if several => return fail(403, &format!("Analytics disabled for project {project}")),
            Some(false) => return fail(403, "Analytics disabled for this project"),
            None if several => return fail(400, &format!("Project {project} not found")),
            None => return fail(400, "Project not found"),
        }
    }

    let agent = given("user-agent").unwrap_or_default();
    let visitor = visitor(&address, agent);
    for event in &mut events {
        let agent = event["userAgent"].as_str().filter(|agent| !agent.is_empty()).unwrap_or(agent).to_owned();
        for (name, usual) in ["deviceType", "browser", "os"].into_iter().zip(describe(&agent)) {
            if event[name].as_str().is_none_or(str::is_empty) {
                event[name] = usual.into();
            }
        }
        event["userAgent"] = Some(agent).filter(|agent| !agent.is_empty()).into();
    }
    if let Err(error) = save(&app, &events.into(), &visitor).await {
        // The visitor can do nothing about it.
        tracing::warn!("could not save visits: {error:#}");
    }
    empty()
}

async fn save(app: &Shared, events: &Value, visitor: &str) -> Result<(), rigo_common::db::Error> {
    macro_rules! events {
        () => {
            "jsonb_to_recordset($1) AS e (\"projectId\" uuid, \"sessionId\" text, \"eventType\" text, path text,
               referrer text, \"userAgent\" text, \"deviceType\" text, browser text, os text, \"screenWidth\" int,
               \"screenHeight\" int, duration int, \"eventData\" jsonb)"
        };
    }
    const SAVE: &str = concat!(
        "WITH event AS (SELECT * FROM ", events!(), "),
         view AS (
           INSERT INTO page_views (project_id, visitor_id, session_id, path, referrer, user_agent, device_type,
             duration_ms)
           SELECT \"projectId\", $2, \"sessionId\", path, referrer, \"userAgent\", \"deviceType\", coalesce(duration, 0)
           FROM event WHERE \"eventType\" = 'page_view'
         )
         INSERT INTO analytics_events (project_id, visitor_id, session_id, event_type, path, referrer, user_agent,
           device_type, browser, os, screen_width, screen_height, duration, event_data)
         SELECT \"projectId\", $2, \"sessionId\", \"eventType\", path, referrer, \"userAgent\", \"deviceType\",
           browser, os, \"screenWidth\", \"screenHeight\", coalesce(duration, 0), nullif(\"eventData\", 'null')
         FROM event"
    );
    app.db.all(SAVE, params![document(events), visitor]).await?;
    if events.as_array().is_none_or(|events| events.iter().all(|event| event["eventType"] != "page_leave")) {
        return Ok(());
    }
    // How long a page was open is known when it is left.
    const LEAVE: &str = concat!(
        "UPDATE page_views SET duration_ms = visit.duration
         FROM (
           SELECT DISTINCT ON (e.\"projectId\", e.\"sessionId\", e.path) v.id, coalesce(e.duration, 0) AS duration
           FROM ", events!(), "
           JOIN page_views v ON v.project_id = e.\"projectId\" AND v.session_id = e.\"sessionId\" AND v.path = e.path
           WHERE e.\"eventType\" = 'page_leave'
           ORDER BY e.\"projectId\", e.\"sessionId\", e.path, v.created_at DESC, v.id DESC
         ) visit
         WHERE page_views.id = visit.id"
    );
    app.db.all(LEAVE, params![document(events)]).await?;
    Ok(())
}

/// Lets in all members of the project's workspace.
async fn open(app: &Shared, project: &str, user: Uuid) -> Result<(), Failure> {
    const QUERY: &str = "
        SELECT m.role FROM projects p
        LEFT JOIN workspace_members m ON m.workspace_id = p.workspace_id AND m.user_id = $2
        WHERE p.id = $1 AND p.deleted_at IS NULL";
    let id = Some(project).filter(|project| zod::is_uuid(project));
    match app.db.one(QUERY, params![id, user]).await? {
        None => fail(404, "Project not found"),
        Some(found) if found["role"].is_null() => fail(403, "Forbidden"),
        Some(_) => Ok(()),
    }
}

/// From when until when.
type Span = [String; 2];

/// The days asked for, and as many before them.
fn spans(asked: &Asked) -> [Span; 2] {
    let days = match asked.get("range").map(String::as_str) {
        Some("7d") => 7,
        Some("90d") => 90,
        _ => 30,
    };
    let now = Utc::now();
    let ago = |times: i32| iso(now - TimeDelta::days(days) * times);
    [[ago(1), iso(now)], [ago(2), ago(1)]]
}

/// The same query for visits from either table. Before there was one for views
/// there were only events, which do not say who the visitor was.
macro_rules! seen {
    ($($query:literal)+) => {
        [
            concat!(
                "WITH seen AS (
                   SELECT visitor_id AS visitor, session_id AS session, path, nullif(duration_ms, 0) AS duration,
                     referrer, device_type, created_at AS at, true AS viewed
                   FROM page_views WHERE project_id = $1 AND created_at >= $2 AND created_at < $3
                 )", $($query),+
            ),
            concat!(
                "WITH seen AS (
                   SELECT session_id AS visitor, session_id AS session, path, duration, referrer, device_type,
                     timestamp AS at, event_type = 'page_view' AS viewed
                   FROM analytics_events WHERE project_id = $1 AND timestamp >= $2 AND timestamp < $3
                 )", $($query),+
            ),
        ]
    };
}

const ANY: &str = "
    SELECT EXISTS (
      SELECT 1 FROM page_views WHERE project_id = $1 AND created_at >= $2 AND created_at < $3
    ) AS found";

async fn seen(app: &Shared, queries: [&'static str; 2], project: &str, span: &Span) -> Result<Vec<Value>, Failure> {
    let values = params![project, &span[0], &span[1]];
    let found = app.db.one(ANY, values).await?.is_some_and(|row| row["found"] == true);
    Ok(app.db.all(queries[usize::from(!found)], values).await?)
}

/// To two decimals.
fn round(number: f64) -> Value {
    crate::db::plain(((number * 100.0 + 0.5).floor() / 100.0).into())
}

/// Adds which part of the total each row is, and names its first column.
fn shares(rows: &mut [Value], number: &str) {
    let count = |row: &Value| row[number].as_f64().unwrap_or_default();
    let total: f64 = rows.iter().map(count).sum();
    for row in rows {
        row["percent"] = round(if total > 0.0 { count(row) / total * 100.0 } else { 0.0 });
    }
}

pub async fn overview(State(app): State<Shared>, User(user): User, Path(project): One, asked: Asked) -> Answer {
    open(&app, &project, user).await?;
    let queries = seen!(
        ", session AS (
             SELECT session, count(*) FILTER (WHERE viewed) AS views
             FROM seen GROUP BY session
           )
           SELECT count(DISTINCT visitor)::float8 AS visitors, count(*) FILTER (WHERE viewed)::float8 AS \"pageViews\",
             (SELECT count(*) FROM session)::float8 AS sessions,
             (SELECT count(*) FROM session WHERE views = 1)::float8 AS bounces,
             coalesce(round(avg(duration)), 0)::float8 AS duration
           FROM seen"
    );
    let mut totals = [[0.0; 5]; 2];
    for (span, totals) in spans(&asked).iter().zip(&mut totals) {
        let row = seen(&app, queries, &project, span).await?.pop().unwrap_or_default();
        let number = |name: &str| row[name].as_f64().unwrap_or_default();
        let sessions = number("sessions");
        let bounced = if sessions > 0.0 { number("bounces") / sessions * 100.0 } else { 0.0 };
        *totals = [number("visitors"), number("pageViews"), sessions, number("duration"), bounced];
    }
    let [now, before] = totals;
    let mut overview = json!({});
    let mut changes = json!({});
    for (index, name) in ["visitors", "pageViews", "sessions", "avgDuration", "bounceRate"].into_iter().enumerate() {
        let (now, before) = (now[index], before[index]);
        overview[name] = crate::db::plain(now.into());
        changes[name] = match before {
            0.0 => (if now > 0.0 { 100 } else { 0 }).into(),
            before => round((now - before) / before * 100.0),
        };
    }
    overview["changes"] = changes;
    data(overview)
}

/// For each day, also those without visits.
pub async fn days(State(app): State<Shared>, User(user): User, Path(project): One, asked: Asked) -> Answer {
    open(&app, &project, user).await?;
    let queries = seen!(
        "SELECT day::date::text AS date, coalesce(visitors, 0) AS visitors, coalesce(views, 0) AS \"pageViews\"
           FROM generate_series(($2::timestamptz AT TIME ZONE 'UTC')::date, ($3::timestamptz AT TIME ZONE 'UTC')::date,
             interval '1 day') AS day
           LEFT JOIN (
             SELECT (at AT TIME ZONE 'UTC')::date AS date, count(DISTINCT visitor)::int AS visitors,
               count(*) FILTER (WHERE viewed)::int AS views
             FROM seen GROUP BY 1
           ) seen ON seen.date = day::date
           ORDER BY day"
    );
    data(seen(&app, queries, &project, &spans(&asked)[0]).await?)
}

fn limit(asked: &Asked, usual: i64) -> i64 {
    asked.get("limit").and_then(|text| whole_number(text)).unwrap_or(usual).clamp(1, 100)
}

/// Those the site reports with `window._da.trackEvent`.
pub async fn events(State(app): State<Shared>, User(user): User, Path(project): One, asked: Asked) -> Answer {
    open(&app, &project, user).await?;
    const QUERY: &str = "
        SELECT coalesce(event_data->>'name', event_type) AS \"eventName\", count(*)::int AS count,
          max(timestamp)::text AS \"lastSeen\"
        FROM analytics_events
        WHERE project_id = $1 AND event_type = 'custom' AND timestamp >= $2 AND timestamp < $3
        GROUP BY 1 ORDER BY count(*) DESC, 1 LIMIT $4";
    let [[from, until], _] = spans(&asked);
    data(app.db.all(QUERY, params![&project, from, until, limit(&asked, 50)]).await?)
}

pub async fn pages(State(app): State<Shared>, User(user): User, Path(project): One, asked: Asked) -> Answer {
    open(&app, &project, user).await?;
    let queries = seen!(
        "SELECT path, count(*) FILTER (WHERE viewed)::int AS views, count(DISTINCT visitor)::int AS visitors,
             coalesce(round(avg(duration)), 0)::float8 AS \"avgDuration\"
           FROM seen GROUP BY path ORDER BY views DESC, path LIMIT 100"
    );
    let mut pages = seen(&app, queries, &project, &spans(&asked)[0]).await?;
    pages.truncate(limit(&asked, 10) as usize);
    data(pages)
}

pub async fn referrers(State(app): State<Shared>, User(user): User, Path(project): One, asked: Asked) -> Answer {
    open(&app, &project, user).await?;
    let queries = seen!(
        r"SELECT CASE
             WHEN coalesce(referrer, '') = '' THEN 'Direct'
             WHEN referrer ~* '(google|bing|yahoo|duckduckgo|baidu|yandex|ecosia)\.\w' THEN CASE
               WHEN referrer ~* 'google' THEN 'Google'
               WHEN referrer ~* 'bing' THEN 'Bing'
               WHEN referrer ~* 'yahoo' THEN 'Yahoo'
               WHEN referrer ~* 'duckduckgo' THEN 'DuckDuckGo'
               WHEN referrer ~* 'baidu' THEN 'Baidu'
               WHEN referrer ~* 'yandex' THEN 'Yandex'
               ELSE 'Ecosia'
             END
             WHEN referrer ~* '(twitter|x)\.com' THEN 'Twitter/X'
             WHEN referrer ~* 'facebook\.com|fb\.com' THEN 'Facebook'
             WHEN referrer ~* 'instagram\.com' THEN 'Instagram'
             WHEN referrer ~* 'linkedin\.com' THEN 'LinkedIn'
             WHEN referrer ~* 'reddit\.com' THEN 'Reddit'
             WHEN referrer ~* 'youtube\.com' THEN 'YouTube'
             WHEN referrer ~* 'tiktok\.com' THEN 'TikTok'
             WHEN referrer ~* 'pinterest\.com' THEN 'Pinterest'
             WHEN referrer ~* 'github\.com' THEN 'GitHub'
             ELSE substring(referrer FROM '(?:https?://)?(?:www\.)?([^/]+)')
           END AS source,
           CASE
             WHEN coalesce(referrer, '') = '' THEN 'direct'
             WHEN referrer ~* '(google|bing|yahoo|duckduckgo|baidu|yandex|ecosia)\.\w' THEN 'search'
             WHEN referrer ~* '(twitter|x|facebook|fb|instagram|linkedin|reddit|youtube|tiktok|pinterest)\.com'
               THEN 'social'
             ELSE 'referral'
           END AS type,
           count(*)::int AS visits
         FROM seen WHERE viewed GROUP BY 1, 2 ORDER BY visits DESC, source LIMIT 20"
    );
    let mut sources = seen(&app, queries, &project, &spans(&asked)[0]).await?;
    shares(&mut sources, "visits");
    data(sources)
}

pub async fn devices(State(app): State<Shared>, User(user): User, Path(project): One, asked: Asked) -> Answer {
    open(&app, &project, user).await?;
    let queries = seen!(
        "SELECT coalesce(device_type, 'Unknown') AS device, count(DISTINCT visitor)::int AS count
           FROM seen GROUP BY 1 ORDER BY count DESC, device LIMIT 100"
    );
    let mut devices = seen(&app, queries, &project, &spans(&asked)[0]).await?;
    shares(&mut devices, "count");
    data(devices)
}

macro_rules! sessions_by {
    ($column:literal) => {
        concat!(
            "SELECT coalesce(", $column, ", 'Unknown') AS ", $column, ", count(DISTINCT session_id)::int AS count
             FROM analytics_events WHERE project_id = $1 AND timestamp >= $2 AND timestamp < $3
             GROUP BY 1 ORDER BY count DESC, 1 LIMIT 100"
        )
    };
}

async fn sessions(app: &Shared, query: &'static str, project: &str, user: Uuid, asked: &Asked) -> Answer {
    open(app, project, user).await?;
    let [[from, until], _] = spans(asked);
    let mut rows = app.db.all(query, params![project, from, until]).await?;
    shares(&mut rows, "count");
    data(rows)
}

pub async fn browsers(State(app): State<Shared>, User(user): User, Path(project): One, asked: Asked) -> Answer {
    sessions(&app, sessions_by!("browser"), &project, user, &asked).await
}

pub async fn systems(State(app): State<Shared>, User(user): User, Path(project): One, asked: Asked) -> Answer {
    sessions(&app, sessions_by!("os"), &project, user, &asked).await
}

/// Who visited in the last five minutes.
pub async fn realtime(State(app): State<Shared>, User(user): User, Path(project): One) -> Answer {
    open(&app, &project, user).await?;
    let queries = seen!(
        "SELECT NULL AS path, count(DISTINCT visitor)::int AS visitors, 0 AS place FROM seen
           UNION ALL (
             SELECT path, count(DISTINCT visitor)::int, 1 FROM seen WHERE viewed
             GROUP BY path ORDER BY 2 DESC, 1 LIMIT 100
           )
           ORDER BY place, visitors DESC, path"
    );
    let span = [iso(Utc::now() - TimeDelta::minutes(5)), "infinity".into()];
    let mut rows = seen(&app, queries, &project, &span).await?.into_iter();
    let active = rows.next().unwrap_or_default()["visitors"].clone();
    let pages: Vec<_> = rows.map(|page| json!({ "path": page["path"], "visitors": page["visitors"] })).collect();
    data(json!({ "activeVisitors": active, "pages": pages }))
}

pub async fn settings(State(app): State<Shared>, User(user): User, Path(project): One) -> Answer {
    open(&app, &project, user).await?;
    let row = app.db.one("SELECT enabled FROM analytics_settings WHERE project_id = $1", params![&project]).await?;
    let snippet = format!(
        "<meta name=\"doable-project-id\" content=\"{project}\"><script src=\"{}/analytics/script.js\" defer></script>",
        *URL
    );
    let enabled = row.is_some_and(|row| row["enabled"] == true);
    data(json!({ "enabled": enabled, "trackingSnippet": snippet }))
}

pub async fn update_settings(State(app): State<Shared>, User(user): User, Path(project): One, body: Json) -> Answer {
    open(&app, &project, user).await?;
    let body = body.fields(&SETTINGS)?;
    const QUERY: &str = "
        INSERT INTO analytics_settings (project_id, enabled, updated_at) VALUES ($1, $2, now())
        ON CONFLICT (project_id) DO UPDATE SET enabled = excluded.enabled, updated_at = now()
        RETURNING enabled, updated_at AS \"updatedAt\"";
    data(app.db.one(QUERY, params![&project, body["enabled"].as_bool()]).await?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browsers_are_told_apart() {
        for (agent, seen) in [
            ("", ["desktop", "Unknown", "Unknown"]),
            (
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 \
                 Safari/537.36 Edg/140.0",
                ["desktop", "Edge", "Windows"],
            ),
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605 Version/18.0 Mobile Safari/604",
                ["mobile", "Safari", "iOS"],
            ),
            ("Mozilla/5.0 (Linux; Android 15) Chrome/140.0 Mobile Safari/537.36", ["mobile", "Chrome", "Android"]),
            ("Mozilla/5.0 (iPad; CPU OS 18_0) CriOS/140 Mobile Safari/604", ["tablet", "Chrome", "iOS"]),
            ("Mozilla/5.0 (X11; Linux x86_64) Chromium/140 Chrome/140 Safari/537", ["desktop", "Chromium", "Linux"]),
        ] {
            assert_eq!(describe(agent), seen, "{agent}");
        }
    }
}
