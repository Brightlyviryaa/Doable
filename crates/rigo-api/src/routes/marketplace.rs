//! The marketplace: environments that users publish and others install. Also
//! exports and imports environments as files.

use std::{collections::HashMap, sync::LazyLock};

use aws_lc_rs::digest::{SHA256, digest};
use axum::{
    extract::{
        Multipart, Path, Query, State,
        multipart::{MultipartError, MultipartRejection},
    },
    http::{HeaderName, StatusCode, header},
    response::IntoResponse,
};
use chrono::Utc;
use rigo_common::db::Error;
use reqwest::{Client, Url, redirect::Policy};
use serde_json::{Value, json};
use tokio::{sync::Semaphore, task::spawn_blocking};
use uuid::Uuid;

use super::{check_member, environments, moderation::parse, whole_number};
use crate::{
    Shared,
    bundle::{self, JSON, ZIP},
    db::{array, is_duplicate, iso, json as document},
    http::{Answer, Failure, Json, User, answer, data, fail, refuse},
    limits::{DOWNLOAD_TIMEOUT, MAX_IMPORTS, MAX_REPOSITORY, MAX_SKILL_BODY},
    params,
    zod::{Rule, Schema, count, is_uuid, list as many, object, one_of, text, uuid},
};

type One = Path<String>;
type Two = Path<(String, String)>;
type Asked = Query<HashMap<String, String>>;

const MISSING: &str = "Listing not found";

static BROWSE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("category", text().optional()),
        ("search", text().max(200).optional()),
        ("tags", text().optional()),
        ("featured", one_of(&["true", "false"]).optional()),
        ("sort", one_of(&["popular", "newest", "rating"]).optional()),
        ("limit", Schema::Number { whole: true, min: Some(1.0), max: Some(100.0) }.optional()),
        ("offset", count().optional()),
    ])
});
static REVIEW: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("rating", Schema::Number { whole: true, min: Some(1.0), max: Some(5.0) }),
        ("title", text().max(100).optional()),
        ("body", text().max(2000).optional()),
    ])
});
static CREATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("environmentId", uuid()),
        ("categoryId", uuid().optional()),
        ("title", text().min(1).max(100)),
        ("slug", text().min(1).max(100).rule(Rule::Pattern(bundle::is_slug, "Invalid"))),
        ("shortDesc", text().max(200).optional()),
        ("longDesc", text().max(5000).optional()),
        ("tags", many(text().max(30)).max(10).optional()),
        ("version", text().max(20).optional()),
    ])
});
static UPDATE: LazyLock<Schema> = LazyLock::new(|| {
    object([
        ("categoryId", uuid().nullish()),
        ("title", text().min(1).max(100).optional()),
        ("shortDesc", text().max(200).optional()),
        ("longDesc", text().max(5000).optional()),
        ("tags", many(text().max(30)).max(10).optional()),
        ("version", text().max(20).optional()),
        ("changelog", text().max(5000).optional()),
    ])
});
static BUILD: LazyLock<Schema> = LazyLock::new(|| object([("format", one_of(&[JSON, ZIP]).optional())]));
static IMPORT: LazyLock<Schema> = LazyLock::new(|| {
    let file = || many(object([("filename", text()), ("content", text())]));
    object([
        ("version", one_of(&["1.0.0"])),
        ("exportedAt", text()),
        (
            "environment",
            object([
                ("name", text().min(1).max(100)),
                ("description", text().max(500)),
                ("icon", text().max(50)),
                ("color", text().max(20)),
            ]),
        ),
        ("skills", many(object([("name", text()), ("content", text()), ("scope", text())]))),
        ("rules", many(object([("name", text()), ("content", text()), ("filePatterns", many(text()))]))),
        ("instructions", file()),
        ("knowledgeFiles", file()),
    ])
});
static IMPORT_URL: LazyLock<Schema> = LazyLock::new(|| object([("url", text().rule(Rule::Url))]));

/// A listing, with who made it and how much is in it. The average is text, as
/// clients got it before.
macro_rules! listing {
    () => {
        "ml.id, environment_id, publisher_id, category_id, title, ml.slug, short_desc, long_desc, tags, version,
         changelog, install_count, avg_rating::text, review_count, ml.status, ml.featured, published_at,
         ml.created_at, ml.updated_at, bundle_format, bundle_size, bundle_sha256, manifest_summary,
         requires_review_reason"
    };
}
macro_rules! listings {
    ($($rest:expr),+) => {
        concat!(
            "SELECT ", listing!(), ", u.display_name AS publisher_name, u.avatar_url AS publisher_avatar,
               coalesce(u.is_verified_publisher, false) AS publisher_verified,
               mc.name AS category_name, mc.slug AS category_slug, mc.icon AS category_icon,
               skill_count, rule_count, knowledge_count, connector_count ",
            matching!($($rest),+)
        )
    };
}
macro_rules! matching {
    ($($rest:expr),+) => {
        concat!(
            "FROM marketplace_listings ml
             JOIN users u ON u.id = ml.publisher_id
             LEFT JOIN marketplace_categories mc ON mc.id = ml.category_id
             CROSS JOIN LATERAL (
               SELECT
                 (SELECT count(*)::int FROM environment_skill_refs WHERE environment_id = ml.environment_id)
                   AS skill_count,
                 (SELECT count(*)::int FROM environment_rule_refs WHERE environment_id = ml.environment_id)
                   AS rule_count,
                 (SELECT count(*)::int FROM environment_knowledge WHERE environment_id = ml.environment_id)
                   AS knowledge_count,
                 (SELECT count(*)::int FROM environment_connector_refs WHERE environment_id = ml.environment_id)
                   AS connector_count
             ) counted ", $($rest),+
        )
    };
}
// Installing an empty one would look as if it did not work.
macro_rules! browsed {
    () => {
        "WHERE ml.status = 'published' AND skill_count + rule_count + knowledge_count + connector_count > 0
           AND ($1::text IS NULL OR mc.slug = $1)
           AND ($2::text IS NULL OR title ILIKE $2 OR short_desc ILIKE $2 OR long_desc ILIKE $2)
           AND ($3::text[] IS NULL OR tags && $3)
           AND (NOT $4::bool OR ml.featured) "
    };
}

async fn browse(app: &Shared, asked: &Value) -> Result<(Vec<Value>, Value), Failure> {
    const PAGE: &str = listings!(
        browsed!(),
        "ORDER BY
           CASE WHEN $5 = 'newest' THEN published_at END DESC NULLS LAST,
           CASE WHEN $5 = 'popular' THEN install_count END DESC,
           CASE WHEN $5 <> 'newest' THEN avg_rating END DESC NULLS LAST,
           CASE WHEN $5 = 'rating' THEN review_count END DESC,
           ml.created_at DESC, ml.id
         LIMIT $6 OFFSET $7"
    );
    const TOTAL: &str = concat!("SELECT count(*)::int AS total ", matching!(browsed!()));
    let given = |name: &str| asked[name].as_str().filter(|value| !value.is_empty());
    let search = given("search").map(|text| format!("%{text}%"));
    let tags = given("tags").map(|tags| tags.split(',').map(str::trim).filter(|tag| !tag.is_empty()).collect());
    let tags = || tags.as_ref().filter(|tags: &&Vec<_>| !tags.is_empty()).map(|tags| array(tags));
    let featured = given("featured") == Some("true");
    let number = |name: &str, usual| asked[name].as_i64().unwrap_or(usual);
    let sort = given("sort").unwrap_or("popular");
    let values = params![
        given("category"),
        search.as_ref(),
        tags(),
        featured,
        sort,
        number("limit", 24).clamp(0, 100),
        number("offset", 0),
    ];
    let page = app.db.all(PAGE, values).await?;
    let total = app.db.one(TOTAL, params![given("category"), search.as_ref(), tags(), featured]).await?;
    Ok((page, total.unwrap_or_default()["total"].take()))
}

const CATEGORIES: &str = "SELECT * FROM marketplace_categories ORDER BY sort_order, name";

pub async fn overview(State(app): State<Shared>) -> Answer {
    let (featured, total) = browse(&app, &json!({ "limit": 12 })).await?;
    let categories = app.db.all(CATEGORIES, &[]).await?;
    answer(
        200,
        json!({
            "data": { "categories": categories, "featured": featured, "total": total },
            "links": {
                "listings": "/marketplace/listings",
                "categories": "/marketplace/categories",
                "featured": "/marketplace/featured",
            },
        }),
    )
}

pub async fn categories(State(app): State<Shared>) -> Answer {
    data(app.db.all(CATEGORIES, &[]).await?)
}

pub async fn featured(State(app): State<Shared>) -> Answer {
    let (featured, _) = browse(&app, &json!({ "featured": "true", "limit": 12 })).await?;
    data(featured)
}

pub async fn list(State(app): State<Shared>, Query(asked): Asked) -> Answer {
    let (page, total) = browse(&app, &parse(asked, &BROWSE)?).await?;
    answer(200, json!({ "data": page, "total": total }))
}

/// For other sites.
pub async fn feed(State(app): State<Shared>, Query(asked): Asked) -> Answer {
    let number = |name: &str| asked.get(name).and_then(|text| whole_number(text)).unwrap_or_default().max(0);
    let limit = Some(number("limit")).filter(|limit| *limit > 0).unwrap_or(50);
    let (listings, _) = browse(&app, &json!({ "limit": limit, "offset": number("offset") })).await?;
    let items: Vec<_> = listings
        .iter()
        .map(|listing| {
            json!({
                "id": listing["id"], "slug": listing["slug"], "name": listing["title"],
                "description": listing["short_desc"], "category": listing["category_slug"],
                "version": listing["version"], "rating": listing["avg_rating"],
                "installs": listing["install_count"], "publishedAt": listing["published_at"],
            })
        })
        .collect();
    let feed = json!({ "version": "1.0", "generatedAt": iso(Utc::now()), "items": items });
    let headers = [(header::CACHE_CONTROL, "public, max-age=60")];
    Ok((headers, axum::Json(feed)).into_response())
}

/// One that is not published is only for who made it, and for admins.
async fn find(app: &Shared, slug: &str, user: Result<User, Failure>) -> Result<Value, Failure> {
    const QUERY: &str = listings!(
        "WHERE ml.slug = $1 AND (ml.status = 'published' OR ml.publisher_id = $2
           OR EXISTS (SELECT FROM users WHERE id = $2 AND is_platform_admin))"
    );
    let user = user.ok().map(|User(user)| user);
    app.db.one(QUERY, params![slug, user]).await?.map_or_else(|| fail(404, MISSING), Ok)
}

pub async fn read(State(app): State<Shared>, user: Result<User, Failure>, Path(slug): One) -> Answer {
    let listing = find(&app, &slug, user).await?;
    const QUERY: &str = "SELECT * FROM environments WHERE id = $1";
    let environment = app.db.one(QUERY, params![listing["environment_id"].as_str()]).await?;
    let mut environment = environments::complete(&app, environment.unwrap_or_default()).await?;
    // How to reach a connector is not for everybody: addresses and arguments
    // can have keys in them.
    for connector in environment["connectors"].as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
        connector.retain(|name, _| {
            ["id", "name", "description", "transport_type", "auth_type", "scope"].contains(&name.as_str())
        });
    }
    data(json!({ "listing": listing, "environment": environment }))
}

pub async fn reviews(State(app): State<Shared>, user: Result<User, Failure>, Path(slug): One) -> Answer {
    let listing = find(&app, &slug, user).await?;
    const QUERY: &str = "
        SELECT r.*, u.display_name AS user_name, u.avatar_url AS user_avatar
        FROM marketplace_reviews r JOIN users u ON u.id = r.user_id
        WHERE listing_id = $1 ORDER BY r.created_at DESC LIMIT 500";
    data(app.db.all(QUERY, params![listing["id"].as_str()]).await?)
}

pub async fn download(State(app): State<Shared>, Path(slug): One, Query(asked): Asked) -> Answer {
    let format = asked.get("format").map_or(JSON, String::as_str);
    let (kind, end) = match format {
        JSON => ("application/json", "json"),
        ZIP => ("application/zip", "zip"),
        _ => return fail(400, &format!("Unsupported format: {format}")),
    };
    let listing = find(&app, &slug, fail(401, "")).await?;
    let version = listing["version"].as_str().unwrap_or_default();
    let Some((contents, hash)) = stored(&app, &listing, format).await? else {
        return fail(404, &format!("No artifact in format {format}"));
    };
    // Versions can be anything their makers write.
    let version = version.replace(|c: char| !c.is_ascii_alphanumeric() && !".-_+".contains(c), "_");
    let headers = [
        (header::CONTENT_TYPE, kind.to_owned()),
        (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{slug}-{version}.{end}\"")),
        (HeaderName::from_static("x-bundle-sha256"), hash),
        (header::CACHE_CONTROL, "public, max-age=300".into()),
    ];
    Ok((headers, contents).into_response())
}

/// The bundle of the listing's version, and its hash.
async fn stored(app: &Shared, listing: &Value, format: &str) -> Result<Option<(Vec<u8>, String)>, Failure> {
    const QUERY: &str = "
        SELECT encode(contents, 'hex') AS contents, sha256 FROM marketplace_bundle_artifacts
        WHERE listing_id = $1 AND version = $2 AND format = $3";
    let values = params![listing["id"].as_str(), listing["version"].as_str(), format];
    let Some(found) = app.db.one(QUERY, values).await? else { return Ok(None) };
    let contents = hex::decode(found["contents"].as_str().unwrap_or_default())?;
    Ok(Some((contents, found["sha256"].as_str().unwrap_or_default().into())))
}

// Installing

pub async fn install(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    if !is_uuid(&id) {
        return fail(404, MISSING);
    }
    let body = body.value()?;
    let Some(workspace) = body["workspaceId"].as_str().filter(|id| !id.is_empty()) else {
        return fail(400, "workspaceId is required");
    };
    check_member(&app, workspace, user).await?;
    const QUERY: &str = listings!("WHERE ml.id = $1 AND ml.status = 'published'");
    let Some(listing) = app.db.one(QUERY, params![&id]).await? else { return fail(404, MISSING) };
    if installed(&app, &id, workspace).await?.is_some() {
        return fail(409, "Already installed in this workspace");
    }
    let count = |name: &str| listing[name].as_i64().unwrap_or_default();
    if ["skill_count", "rule_count", "knowledge_count", "connector_count"].map(count) == [0; 4] {
        return refuse(
            400,
            json!({
                "error": "This bundle is empty and cannot be installed. \
                          It has no skills, rules, knowledge, or connectors.",
                "code": "EMPTY_BUNDLE",
            }),
        );
    }

    let format = listing["bundle_format"].as_str().unwrap_or(JSON).to_owned();
    let manifest = match stored(&app, &listing, &format).await? {
        Some((contents, _)) => spawn_blocking(move || bundle::decode(&contents, &format)).await??,
        // Listings are older than bundles.
        None => describe(&app, &listing).await?,
    };
    let environment = match unpack(&app, workspace, user, &manifest, Some(&listing)).await {
        Err(error) if is_duplicate(&error) => {
            return fail(409, "Already installed in this workspace");
        }
        environment => environment?,
    };
    let install = installed(&app, &id, workspace).await?;
    answer(201, json!({ "data": { "install": install, "environment": environment } }))
}

async fn installed(app: &Shared, listing: &str, workspace: &str) -> Result<Option<Value>, Failure> {
    const QUERY: &str = "SELECT * FROM marketplace_installs WHERE listing_id = $1 AND workspace_id = $2";
    Ok(app.db.one(QUERY, params![listing, workspace]).await?)
}

/// Makes an environment from a bundle, and applies it to the workspace.
async fn unpack(
    app: &Shared,
    workspace: &str,
    user: Uuid,
    manifest: &Value,
    listing: Option<&Value>,
) -> Result<Value, Error> {
    const QUERY: &str = "
        WITH environment AS (
          INSERT INTO environments (workspace_id, created_by, name, description, icon, color, scope)
          SELECT $1, $2, left(name, 100), description, icon, color, 'workspace'
          FROM jsonb_to_record($3::jsonb->'metadata') AS m (name text, description text, icon text, color text)
          RETURNING *
        ), skills AS (
          INSERT INTO context_skills (workspace_id, scope, skill_name, description, skill_content)
          SELECT $1, 'workspace', name, coalesce(description, ''), content
          FROM jsonb_to_recordset($3::jsonb->'skills') AS s (name text, description text, content text)
          RETURNING id
        ), skill_refs AS (
          INSERT INTO environment_skill_refs (environment_id, skill_id)
          SELECT environment.id, skills.id FROM environment, skills
        ), rules AS (
          INSERT INTO context_rules (workspace_id, scope, rule_name, content, file_patterns)
          SELECT $1, 'workspace', name, content, \"filePatterns\"
          FROM jsonb_to_recordset($3::jsonb->'rules') AS r (name text, content text, \"filePatterns\" text[])
          RETURNING id
        ), rule_refs AS (
          INSERT INTO environment_rule_refs (environment_id, rule_id)
          SELECT environment.id, rules.id FROM environment, rules
        ), instructions AS (
          INSERT INTO environment_instructions (environment_id, filename, content)
          SELECT environment.id, filename, content
          FROM environment, jsonb_to_recordset($3::jsonb->'instructions') AS i (filename text, content text)
        ), knowledge AS (
          INSERT INTO environment_knowledge (environment_id, filename, content)
          SELECT DISTINCT ON (file->>'filename') environment.id, file->>'filename', file->>'content'
          FROM environment, jsonb_array_elements($3::jsonb->'knowledge') WITH ORDINALITY AS k (file, place)
          WHERE file->>'content' IS NOT NULL
          ORDER BY file->>'filename', place DESC
        ), applied AS (
          INSERT INTO workspace_environments (workspace_id, environment_id, is_default)
          SELECT $1, id, false FROM environment
        ), install AS (
          INSERT INTO marketplace_installs (listing_id, user_id, workspace_id, environment_id, version)
          SELECT $4::uuid, $2, $1, id, $5 FROM environment WHERE $4::uuid IS NOT NULL
          RETURNING listing_id
        ), counted AS (
          UPDATE marketplace_listings SET install_count = install_count + 1
          WHERE id IN (SELECT listing_id FROM install)
        )
        SELECT * FROM environment";
    let [listing, version] = ["id", "version"].map(|name| listing.and_then(|listing| listing[name].as_str()));
    let environment = app.db.one(QUERY, params![workspace, user, document(manifest), listing, version]).await?;
    Ok(environment.unwrap_or_default())
}

/// The skills and rules stay in the workspace, where they may be in use.
pub async fn uninstall(
    State(app): State<Shared>,
    User(user): User,
    Path(id): One,
    Query(asked): Asked,
) -> Answer {
    let Some(workspace) = asked.get("workspaceId").filter(|id| !id.is_empty()) else {
        return fail(400, "workspaceId query param required");
    };
    check_member(&app, workspace, user).await?;
    const QUERY: &str = "
        WITH install AS (
          DELETE FROM marketplace_installs WHERE listing_id = $1 AND workspace_id = $2 RETURNING environment_id
        ), environment AS (
          DELETE FROM environments WHERE id IN (SELECT environment_id FROM install) AND workspace_id = $2
        )
        SELECT * FROM install";
    match app.db.one(QUERY, params![id.parse::<Uuid>().ok(), workspace]).await? {
        Some(_) => data(json!({ "uninstalled": true })),
        None => fail(404, "Not installed"),
    }
}

pub async fn installs(State(app): State<Shared>, User(user): User, Path(workspace): One) -> Answer {
    check_member(&app, &workspace, user).await?;
    const QUERY: &str = "
        SELECT i.*, ml.title AS listing_title
        FROM marketplace_installs i JOIN marketplace_listings ml ON ml.id = i.listing_id
        WHERE i.workspace_id = $1 ORDER BY i.installed_at DESC";
    data(app.db.all(QUERY, params![&workspace]).await?)
}

// Reviews

pub async fn review(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let body = body.validated(&REVIEW)?;
    const QUERY: &str = "
        INSERT INTO marketplace_reviews (listing_id, user_id, rating, title, body)
        SELECT id, $2, $3, coalesce($4, ''), coalesce($5, '')
        FROM marketplace_listings WHERE id = $1 AND status = 'published'
        ON CONFLICT (listing_id, user_id) DO UPDATE SET
          rating = excluded.rating, title = excluded.title, body = excluded.body, updated_at = now()
        RETURNING *";
    let values = params![
        id.parse::<Uuid>().ok(),
        user,
        body["rating"].as_i64(),
        body["title"].as_str(),
        body["body"].as_str(),
    ];
    match app.db.one(QUERY, values).await? {
        Some(review) => answer(201, json!({ "data": review })),
        None => fail(404, MISSING),
    }
}

pub async fn remove_review(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    const QUERY: &str = "DELETE FROM marketplace_reviews WHERE listing_id = $1 AND user_id = $2 RETURNING id";
    match app.db.one(QUERY, params![id.parse::<Uuid>().ok(), user]).await? {
        Some(_) => data(json!({ "deleted": true })),
        None => fail(404, "Review not found"),
    }
}

// Publishing

pub async fn mine(State(app): State<Shared>, User(user): User) -> Answer {
    const QUERY: &str = concat!(
        "SELECT ", listing!(), " FROM marketplace_listings ml WHERE publisher_id = $1 ORDER BY updated_at DESC, id"
    );
    data(app.db.all(QUERY, params![user]).await?)
}

/// A listing, for who made it.
async fn find_own(app: &Shared, id: &str, user: Uuid) -> Result<Value, Failure> {
    const QUERY: &str =
        concat!("SELECT ", listing!(), " FROM marketplace_listings ml WHERE id = $1 AND publisher_id = $2");
    match app.db.one(QUERY, params![id.parse::<Uuid>().ok(), user]).await? {
        Some(listing) => Ok(listing),
        None => fail(403, "Listing not found or not owned by you"),
    }
}

pub async fn create(State(app): State<Shared>, User(user): User, body: Json) -> Answer {
    let body = body.validated(&CREATE)?;
    const OWN: &str = "SELECT id FROM environments WHERE id = $1 AND created_by = $2";
    if app.db.one(OWN, params![body["environmentId"].as_str(), user]).await?.is_none() {
        return fail(403, "Environment not found or not owned by you");
    }
    const QUERY: &str = concat!(
        "INSERT INTO marketplace_listings AS ml
           (environment_id, publisher_id, category_id, title, slug, short_desc, long_desc, tags, version)
         VALUES ($1, $2, (SELECT id FROM marketplace_categories WHERE id = $3), $4, $5, coalesce($6, ''),
           coalesce($7, ''), coalesce($8::text[], '{}'), coalesce($9, '1.0.0'))
         ON CONFLICT (slug) DO NOTHING
         RETURNING ", listing!()
    );
    let field = |name: &str| body[name].as_str();
    let values = params![
        field("environmentId"),
        user,
        field("categoryId"),
        field("title"),
        field("slug"),
        field("shortDesc"),
        field("longDesc"),
        tags(&body),
        field("version"),
    ];
    let Some(listing) = app.db.one(QUERY, values).await? else { return fail(409, "Slug already taken") };
    let bundle = store(&app, &listing, JSON).await?;
    answer(201, json!({ "data": { "listing": listing, "bundle": bundle } }))
}

fn tags(body: &Value) -> Option<crate::db::Param> {
    let tags = body["tags"].as_array()?;
    Some(array(&tags.iter().filter_map(Value::as_str).collect::<Vec<_>>()))
}

pub async fn update(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let body = body.validated(&UPDATE)?;
    find_own(&app, &id, user).await?;
    const QUERY: &str = concat!(
        "UPDATE marketplace_listings ml SET
           category_id = coalesce((SELECT id FROM marketplace_categories WHERE id = $2), category_id),
           title = coalesce($3, title),
           short_desc = coalesce($4, short_desc),
           long_desc = coalesce($5, long_desc),
           tags = coalesce($6, tags),
           version = coalesce($7, version),
           changelog = coalesce($8, changelog),
           updated_at = now()
         WHERE id = $1 RETURNING ", listing!()
    );
    let field = |name: &str| body[name].as_str();
    let values = params![
        &id,
        field("categoryId"),
        field("title"),
        field("shortDesc"),
        field("longDesc"),
        tags(&body),
        field("version"),
        field("changelog"),
    ];
    data(app.db.one(QUERY, values).await?.unwrap_or_default())
}

pub async fn remove(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    find_own(&app, &id, user).await?;
    app.db.all("DELETE FROM marketplace_listings WHERE id = $1", params![&id]).await?;
    data(json!({ "deleted": true }))
}

/// Writes down what is in the environment.
async fn pack(app: &Shared, environment: Option<&str>) -> Result<Value, Failure> {
    const QUERY: &str = "
        SELECT e.name, coalesce(e.description, '') AS description, coalesce(icon, 'box') AS icon,
          coalesce(color, 'blue') AS color,
          (SELECT coalesce(jsonb_agg(jsonb_build_object('name', skill_name, 'content', skill_content,
             'scope', CASE scope WHEN 'project' THEN scope ELSE 'workspace' END, 'description', s.description)
             ORDER BY skill_name), '[]')
           FROM context_skills s JOIN environment_skill_refs r ON r.skill_id = s.id
           WHERE r.environment_id = e.id) AS skills,
          (SELECT coalesce(jsonb_agg(jsonb_build_object('name', rule_name, 'content', content,
             'filePatterns', coalesce(file_patterns, '{}')) ORDER BY rule_name), '[]')
           FROM context_rules s JOIN environment_rule_refs r ON r.rule_id = s.id
           WHERE r.environment_id = e.id) AS rules,
          (SELECT coalesce(jsonb_agg(jsonb_build_object('filename', filename, 'content', coalesce(content, ''))
             ORDER BY filename), '[]')
           FROM environment_instructions WHERE environment_id = e.id) AS instructions,
          (SELECT coalesce(jsonb_agg(jsonb_build_object('filename', filename, 'content', content)
             ORDER BY filename), '[]')
           FROM environment_knowledge WHERE environment_id = e.id) AS knowledge
        FROM environments e WHERE id = $1";
    app.db.one(QUERY, params![environment]).await?.map_or_else(|| fail(404, "Source environment not found"), Ok)
}

/// The listing's bundle, as it would be now.
async fn describe(app: &Shared, listing: &Value) -> Result<Value, Failure> {
    let mut manifest = pack(app, listing["environment_id"].as_str()).await?;
    let mut take = |name: &str| manifest[name].take();
    // One that is there but empty counts.
    let description = listing["short_desc"].as_str().or(listing["long_desc"].as_str()).unwrap_or_default();
    Ok(json!({
        "schemaVersion": "1.0.0",
        "format": JSON,
        "exportedAt": iso(Utc::now()),
        "metadata": {
            "name": listing["title"], "slug": listing["slug"], "description": description, "icon": take("icon"),
            "color": take("color"), "version": listing["version"], "tags": listing["tags"],
        },
        "skills": take("skills"),
        "rules": take("rules"),
        "instructions": take("instructions"),
        "knowledge": take("knowledge"),
        "connectors": [],
    }))
}

/// Makes the listing's bundle again and keeps it.
async fn store(app: &Shared, listing: &Value, format: &'static str) -> Result<Value, Failure> {
    let manifest = describe(app, listing).await?;
    let summary = bundle::summary(&manifest);
    let packed = spawn_blocking(move || bundle::encode(&manifest, format)).await?;
    let packed = packed.or_else(|error| fail(400, &error))?;
    let hash = hex::encode(digest(&SHA256, &packed));
    const QUERY: &str = "
        WITH bundle AS (
          INSERT INTO marketplace_bundle_artifacts (listing_id, version, format, contents, byte_size, sha256)
          VALUES ($1, $2, $3, decode($4, 'hex'), $5, $6)
          ON CONFLICT (listing_id, version, format) DO UPDATE SET
            contents = excluded.contents, byte_size = excluded.byte_size, sha256 = excluded.sha256, created_at = now()
        )
        UPDATE marketplace_listings SET
          bundle_format = $3, bundle_size = $5, bundle_sha256 = $6, manifest_summary = $7,
          requires_review_reason = NULL, updated_at = now()
        WHERE id = $1";
    let size = packed.len() as i64;
    let values = params![
        listing["id"].as_str(),
        listing["version"].as_str(),
        format,
        hex::encode(&packed),
        size,
        &hash,
        document(&summary),
    ];
    app.db.all(QUERY, values).await?;
    Ok(json!({ "format": format, "sha256": hash, "byteSize": size, "summary": summary, "requiresReview": false }))
}

fn format_of(name: &Value) -> &'static str {
    if name == ZIP { ZIP } else { JSON }
}

pub async fn build(State(app): State<Shared>, User(user): User, Path(id): One, body: Json) -> Answer {
    let body = body.validated(&BUILD)?;
    let listing = find_own(&app, &id, user).await?;
    let format = if body["format"].is_null() { &listing["bundle_format"] } else { &body["format"] };
    data(store(&app, &listing, format_of(format)).await?)
}

/// Bundles have no connectors, which are what would need a look by a person, so
/// they are published at once.
pub async fn publish(State(app): State<Shared>, User(user): User, Path(id): One) -> Answer {
    let listing = find_own(&app, &id, user).await?;
    match listing["status"].as_str() {
        Some("published") => return fail(400, "Already published"),
        // An admin took it down.
        Some("rejected" | "unlisted") => return fail(403, "This listing was taken down by a moderator"),
        _ => {}
    }
    let bundle = store(&app, &listing, format_of(&listing["bundle_format"])).await?;
    if ["skills", "rules", "knowledge"].iter().all(|kind| bundle["summary"][kind] == 0) {
        return refuse(
            400,
            json!({
                "error": "Cannot publish an empty bundle. \
                          Add at least one skill, rule, knowledge file, or connector.",
                "code": "EMPTY_BUNDLE",
            }),
        );
    }
    const QUERY: &str = concat!(
        "WITH log AS (
           INSERT INTO marketplace_admin_actions (listing_id, admin_id, action, note)
           VALUES ($1, $2, 'approve', 'Auto-approved (no high-trust connectors).')
         )
         UPDATE marketplace_listings ml SET
           status = 'published', published_at = coalesce(published_at, now()), updated_at = now()
         WHERE id = $1 RETURNING ", listing!()
    );
    let listing = app.db.one(QUERY, params![&id, user]).await?;
    answer(200, json!({ "data": listing, "moderation": { "required": false } }))
}

// Exporting and importing

pub async fn export(State(app): State<Shared>, User(user): User, Path((workspace, id)): Two) -> Answer {
    check_member(&app, &workspace, user).await?;
    environments::find(&app, &workspace, &id).await?;
    let mut found = pack(&app, Some(&id)).await?;
    let mut take = |name: &str| found[name].take();
    data(json!({
        "version": "1.0.0",
        "exportedAt": iso(Utc::now()),
        "environment": {
            "name": take("name"), "description": take("description"), "icon": take("icon"), "color": take("color"),
        },
        "skills": take("skills"),
        "rules": take("rules"),
        "instructions": take("instructions"),
        "knowledgeFiles": take("knowledge"),
    }))
}

pub async fn import(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): One,
    body: Json<MAX_SKILL_BODY>,
) -> Answer {
    let mut body = body.validated(&IMPORT)?;
    check_member(&app, &workspace, user).await?;
    let long = |kind: &str, most: usize| {
        let files = body[kind].as_array().into_iter().flatten();
        files.filter_map(|file| file["filename"].as_str()).any(|name| name.chars().count() > most)
    };
    if long("instructions", 200) || long("knowledgeFiles", 255) {
        return fail(400, "A filename is too long");
    }
    let mut take = |name: &str| body[name].take();
    let manifest = json!({
        "metadata": take("environment"), "skills": take("skills"), "rules": take("rules"),
        "instructions": take("instructions"), "knowledge": take("knowledgeFiles"),
    });
    answer(201, json!({ "data": unpack(&app, &workspace, user, &manifest, None).await? }))
}

/// Unpacking takes memory, so only a few run at once.
static IMPORTS: Semaphore = Semaphore::const_new(MAX_IMPORTS);

pub async fn import_file(
    State(app): State<Shared>,
    User(user): User,
    Path(workspace): One,
    body: Result<Multipart, MultipartRejection>,
) -> Answer {
    check_member(&app, &workspace, user).await?;
    let _permit = IMPORTS.acquire().await?;
    let unread = |error: MultipartError| {
        let status = if error.status() == StatusCode::PAYLOAD_TOO_LARGE { 413 } else { 400 };
        fail::<()>(status, &error.body_text()).unwrap_err()
    };
    let (mut file, mut format) = (None, ZIP.to_owned());
    if let Ok(mut body) = body {
        while let Some(field) = body.next_field().await.map_err(unread)? {
            match field.name() {
                Some("file") if field.file_name().is_some() => file = Some(field.bytes().await.map_err(unread)?),
                Some("format") => format = field.text().await.map_err(unread)?,
                _ => {}
            }
        }
    }
    let Some(file) = file else { return fail(400, "Missing 'file' field (expected a .zip upload)") };
    if ![JSON, ZIP].contains(&format.as_str()) {
        return fail(400, &format!("Unsupported format: {format}"));
    }
    let manifest = match spawn_blocking(move || bundle::decode(&file, &format)).await? {
        Ok(manifest) => manifest,
        Err(error) => return refuse(400, json!({ "error": "Bundle could not be decoded", "detail": error })),
    };
    answer(201, json!({ "data": unpack(&app, &workspace, user, &manifest, None).await? }))
}

/// Where GitHub has a repository as a zip, and the folder that was meant.
fn repository(url: &str) -> Result<(String, String), Failure> {
    let Some(url) = Url::parse(url).ok().filter(|url| {
        matches!(url.host_str(), Some("github.com" | "www.github.com")) && matches!(url.scheme(), "http" | "https")
    }) else {
        return fail(400, "Only github.com URLs are supported");
    };
    let parts: Vec<_> = url.path_segments().into_iter().flatten().filter(|part| !part.is_empty()).collect();
    let [owner, repository, rest @ ..] = parts.as_slice() else {
        return fail(400, "URL must be /owner/repo[/...]");
    };
    let repository = repository.strip_suffix(".git").unwrap_or(repository);
    let (branch, folder) = match rest {
        ["tree", branch, folder @ ..] => (*branch, folder.join("/")),
        _ => ("HEAD", String::new()),
    };
    Ok((format!("https://codeload.github.com/{owner}/{repository}/zip/{branch}"), folder))
}

pub async fn import_url(State(app): State<Shared>, User(user): User, Path(workspace): One, body: Json) -> Answer {
    static CLIENT: LazyLock<Option<Client>> = LazyLock::new(|| {
        let client = Client::builder().timeout(DOWNLOAD_TIMEOUT).redirect(Policy::none());
        client.user_agent("doable-marketplace-importer").build().ok()
    });
    let body = body.validated(&IMPORT_URL)?;
    check_member(&app, &workspace, user).await?;
    let (url, folder) = repository(body["url"].as_str().unwrap_or_default())?;
    let _permit = IMPORTS.acquire().await?;
    let client = CLIENT.as_ref().ok_or("no HTTP client")?;
    let Ok(mut response) = client.get(url).send().await else { return fail(502, "Could not reach GitHub") };
    if !response.status().is_success() {
        return fail(400, &format!("Failed to fetch repo: {}", response.status().as_u16()));
    }
    let mut file = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if file.len() + chunk.len() > MAX_REPOSITORY {
            return fail(400, "The repository is too large");
        }
        file.extend_from_slice(&chunk);
    }
    let manifest = match spawn_blocking(move || bundle::decode_repository(&file, &folder)).await? {
        Ok(manifest) => manifest,
        Err(error) => {
            let wrong = "Could not decode repo as a Standards Zip bundle";
            return refuse(400, json!({ "error": wrong, "detail": error }));
        }
    };
    answer(201, json!({ "data": unpack(&app, &workspace, user, &manifest, None).await? }))
}

#[cfg(test)]
mod tests {
    use super::repository;

    #[test]
    fn repositories_are_only_on_github() {
        let read = |url| repository(url).ok();
        let zip = |end: &str, folder: &str| Some((format!("https://codeload.github.com/{end}"), folder.to_owned()));
        assert_eq!(read("https://github.com/a/b"), zip("a/b/zip/HEAD", ""));
        assert_eq!(read("https://www.github.com/a/b.git/"), zip("a/b/zip/HEAD", ""));
        assert_eq!(read("https://github.com/a/b/tree/v1/x/y"), zip("a/b/zip/v1", "x/y"));
        for url in ["https://github.com/a", "https://github.com.evil.example/a/b", "file://github.com/a/b", "x"] {
            assert_eq!(read(url), None, "{url}");
        }
    }
}
