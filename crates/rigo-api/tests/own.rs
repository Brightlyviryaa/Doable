//! What the original did not do, or did wrong. Needs `TEST_DATABASE_URL`, see
//! `parity.rs`.

mod common;

use common::{Service, token};
use reqwest::Method;
use rigo_api::{mail, params};
use serde_json::{Value, json};

const PROJECT: &str = "20000000-0000-4000-8000-000000000001";
const COMMENT: &str = "60000000-0000-4000-8000-000000000001";
const ANI: &str = "00000000-0000-4000-8000-00000000000a";

async fn seeded() -> Option<Service> {
    let service = Service::start().await?;
    service.seed().await;
    Some(service)
}

async fn internal(service: &Service, path: &str, secret: &str, body: Value) -> u16 {
    let request = service.request(Method::POST, path).header("x-internal-secret", secret).json(&body);
    request.send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn a_token_from_before_the_mfa_step_opens_nothing() {
    let Some(service) = seeded().await else { return };
    let path = "/folders?workspaceId=10000000-0000-4000-8000-000000000001";
    assert_eq!(service.send(Method::GET, path, "ani", Value::Null).await.0, 200);
    assert_eq!(service.send(Method::GET, path, "mfa", Value::Null).await.0, 401);
    service.stop().await;
}

/// Anyone signed in could read and write these for every project.
#[tokio::test]
async fn chat_and_comments_are_for_those_who_can_open_the_project() {
    let Some(mut service) = seeded().await else { return };
    let comment = json!({ "id": COMMENT, "userId": ANI, "xPercent": 0, "yPercent": 0, "content": "a" });
    // The WebSocket server has no user's token.
    for (path, body) in [("team-chat", json!({ "userId": ANI, "content": "a" })), ("design-comments", comment.clone())] {
        let path = format!("/{path}/{PROJECT}/internal");
        assert_eq!(internal(&service, &path, "wrong", body.clone()).await, 403);
        assert_eq!(internal(&service, &path, "internal-test-secret", body).await, 200);
    }

    let chat = format!("/team-chat/{PROJECT}");
    let comments = format!("/design-comments/{PROJECT}");
    let pin = json!({ "xPercent": 0, "yPercent": 0, "content": "a" });
    // The same comment, as if it were in a project of theirs.
    let through_own = format!("/design-comments/20000000-0000-4000-8000-000000000009/{COMMENT}");
    for (method, path, body) in [
        (Method::GET, chat.clone(), Value::Null),
        (Method::POST, chat, json!({ "content": "a" })),
        (Method::GET, comments.clone(), Value::Null),
        (Method::POST, comments.clone(), pin),
        (Method::PATCH, format!("{comments}/{COMMENT}/resolve"), Value::Null),
        (Method::PATCH, format!("{comments}/{COMMENT}/unresolve"), Value::Null),
        (Method::DELETE, format!("{comments}/{COMMENT}"), Value::Null),
        (Method::PATCH, format!("{through_own}/resolve"), Value::Null),
        (Method::DELETE, through_own, Value::Null),
    ] {
        let (status, _) = service.send(method.clone(), &path, "budi", body).await;
        assert_eq!(status, 404, "{method} {path}");
    }
    assert!(service.messages.try_recv().is_err());
    let (_, found) = service.send(Method::GET, &comments, "ani", Value::Null).await;
    assert_eq!(found["data"][0]["resolved"], false);
    service.stop().await;
}

#[tokio::test]
async fn a_folder_cannot_be_moved_into_one_inside_it() {
    let Some(service) = seeded().await else { return };
    let [outer, inner] = ["1", "2"].map(|last| format!("30000000-0000-4000-8000-00000000000{last}"));
    let (status, _) = service.send(Method::PATCH, &format!("/folders/{inner}"), "ani", json!({ "parentId": outer })).await;
    assert_eq!(status, 200);
    let (status, _) = service.send(Method::PATCH, &format!("/folders/{outer}"), "ani", json!({ "parentId": inner })).await;
    assert_eq!(status, 400);
    service.stop().await;
}

#[tokio::test]
async fn bodies_that_cannot_be_used() {
    let Some(service) = seeded().await else { return };
    let path = "/workspaces/10000000-0000-4000-8000-000000000001/log-filters";
    let send = async |body: String| {
        let request = service.request(Method::POST, path).bearer_auth(token("ani"));
        let answer = request.header("content-type", "application/json").body(body).send().await.unwrap();
        (answer.status().as_u16(), answer.json::<Value>().await.unwrap())
    };
    assert_eq!(send("{".into()).await, (400, json!({ "error": "Malformed JSON in request body" })));
    assert_eq!(send("x".repeat(1024 * 1024 + 1)).await.0, 413);
    let chat = format!("/team-chat/{PROJECT}");
    assert_eq!(service.send(Method::POST, &chat, "ani", json!({ "content": 5 })).await.0, 400);
    service.stop().await;
}

/// Being in one workspace was enough to change the variables of every other.
#[tokio::test]
async fn variables_and_rules_are_only_reached_through_their_owner() {
    let Some(service) = seeded().await else { return };
    let one = "/workspaces/10000000-0000-4000-8000-000000000001";
    let variable = |last: u8| format!("70000000-0000-4000-8000-00000000000{last}");
    let shop = format!("/projects/{PROJECT}/env-vars");
    let rule = format!("{one}/rules/90000000-0000-4000-8000-000000000009");
    for path in [
        format!("{one}/env-vars/{}", variable(9)),
        // Of the project, not the workspace, and the other way around.
        format!("{one}/env-vars/{}", variable(3)),
        format!("{shop}/{}", variable(1)),
        format!("{shop}/{}", variable(9)),
        format!("{one}/env-vars/x"),
        rule,
        format!("{one}/rules/x"),
        format!("{one}/skills/x"),
    ] {
        let body = json!({ "value": "stolen", "content": "stolen" });
        assert_eq!(service.send(Method::PUT, &path, "ani", body).await.0, 404, "{path}");
        assert_eq!(service.send(Method::DELETE, &path, "ani", Value::Null).await.0, 404, "{path}");
    }
    let (_, value) = service.send(Method::GET, &format!("/env-vars/{}/value", variable(9)), "budi", Value::Null).await;
    assert_eq!(value["data"], "of others");
    assert_eq!(service.send(Method::GET, "/env-vars/x/value", "ani", Value::Null).await.0, 404);
    assert_eq!(service.send(Method::GET, "/workspaces/x/skills", "ani", Value::Null).await.0, 403);
    service.stop().await;
}

#[tokio::test]
async fn a_variable_cannot_get_the_name_of_another() {
    let Some(service) = seeded().await else { return };
    let path = "/workspaces/10000000-0000-4000-8000-000000000001/env-vars/70000000-0000-4000-8000-000000000002";
    let same = json!({ "key": "URL", "target": "all" });
    assert_eq!(service.send(Method::PUT, path, "ani", same).await.0, 409);
    service.stop().await;
}

#[tokio::test]
async fn files_of_two_million_characters_fit() {
    let Some(service) = seeded().await else { return };
    let path = "/workspaces/10000000-0000-4000-8000-000000000001/skills/80000000-0000-4000-8000-000000000001/files";
    let file = |size: usize| json!({ "filePath": "big.txt", "content": "é".repeat(size) });
    assert_eq!(service.send(Method::POST, path, "ani", file(2 * 1024 * 1024)).await.0, 201);
    assert_eq!(service.send(Method::POST, path, "ani", file(2 * 1024 * 1024 + 1)).await.0, 400);
    let (_, files) = service.send(Method::GET, path, "ani", Value::Null).await;
    assert_eq!(files["data"][0]["size"], 2 * 1024 * 1024);
    service.stop().await;
}

/// The key and the variable were encrypted by the original.
#[tokio::test]
async fn envelopes_are_those_of_the_original() {
    let Some(service) = Service::with_envelopes().await else { return };
    service.seed().await;
    let connection = service.db.pool().get().await.unwrap();
    connection
        .batch_execute(
            "INSERT INTO workspace_keys (workspace_id, key_version, wrapped_dek, wrapped_iv, wrapped_tag) VALUES
               ('10000000-0000-4000-8000-000000000001', 1,
                decode('l4HTollTKbJqS/6K9OUIWHhucd+7QZ5F+I64xgn48zM=', 'base64'),
                decode('UjW8s+M3Fz0IbXo5', 'base64'), decode('CLoTz5x69Q7PHJq7Tdsv1w==', 'base64'));
             UPDATE env_vars SET credentials_format = 'envelope_v1', value_encrypted =
                decode('AQAAAAGWdb669PD5NIfx52msCGaJKQ9X7FGtYZjgDywbo0/997B8b8PMVhgJ', 'base64')
             WHERE id = '70000000-0000-4000-8000-000000000001'",
        )
        .await
        .unwrap();
    let value = async |id: &str, user| {
        service.send(Method::GET, &format!("/env-vars/{id}/value"), user, Value::Null).await.1["data"].clone()
    };
    let first = "70000000-0000-4000-8000-000000000001";
    assert_eq!(value(first, "ani").await, "rahasia 🔑");

    // The first workspace has a key, the second gets one.
    let long = "é".repeat(5000);
    for (workspace, user) in [("1", "ani"), ("2", "budi")] {
        let path = format!("/workspaces/10000000-0000-4000-8000-00000000000{workspace}/env-vars");
        let (create, change) = (json!({ "key": "NEW", "value": long }), json!({ "value": "" }));
        // At the same time, as if two people did it.
        let other = json!({ "key": "OTHER", "value": "b" });
        let (new, other) =
            tokio::join!(service.send(Method::POST, &path, user, create), service.send(Method::POST, &path, user, other));
        let id = new.1["data"]["id"].as_str().unwrap();
        assert_eq!(value(id, user).await, long.as_str());
        assert_eq!(value(other.1["data"]["id"].as_str().unwrap(), user).await, "b");
        assert_eq!(service.send(Method::PUT, &format!("{path}/{id}"), user, change).await.0, 200);
        assert_eq!(value(id, user).await, "");
    }
    const FORMATS: &str = "SELECT DISTINCT credentials_format FROM env_vars WHERE key IN ('NEW', 'OTHER')";
    assert_eq!(service.db.all(FORMATS, &[]).await.unwrap(), [json!({ "credentials_format": "envelope_v1" })]);

    let path = format!("/projects/{PROJECT}/env-vars/resolved?target=production");
    let (_, all) = service.send(Method::GET, &path, "ani", Value::Null).await;
    assert_eq!(all["data"], json!({ "KEY": "only here", "NEW": "", "OTHER": "b", "URL": "of the project" }));
    drop(connection);
    service.stop().await;
}

/// Environments of every workspace could be read and changed by anyone.
#[tokio::test]
async fn environments_are_changed_by_their_workspace_only() {
    let Some(service) = seeded().await else { return };
    let base = "/workspaces/10000000-0000-4000-8000-000000000001/environments";
    let id = |kind: char, last: char| format!("{kind}0000000-0000-4000-8000-00000000000{last}");
    let environment = |last: char| format!("{base}/{}", id('a', last));
    let send = async |method: Method, path: String, body: Value| service.send(method, &path, "ani", body).await;

    // Of another workspace, and not published.
    let others = environment('9');
    let everything = json!({ "id": id('8', '1'), "name": "x", "filename": "x", "content": "x" });
    for (method, path) in [
        (Method::GET, others.clone()),
        (Method::PUT, others.clone()),
        (Method::DELETE, others.clone()),
        (Method::POST, format!("{others}/apply")),
        (Method::POST, format!("{others}/default")),
        (Method::POST, format!("{others}/clone")),
        (Method::POST, format!("{others}/skills")),
        (Method::GET, format!("{others}/knowledge")),
        (Method::POST, format!("{others}/knowledge")),
        (Method::PUT, format!("{others}/knowledge/x")),
        (Method::POST, format!("{others}/instructions")),
        (Method::PUT, format!("{others}/instructions/{}", id('c', '9'))),
        (Method::DELETE, format!("{others}/instructions/{}", id('c', '9'))),
        // Through one of their own.
        (Method::PUT, format!("{}/instructions/{}", environment('1'), id('c', '9'))),
        (Method::DELETE, format!("{}/instructions/{}", environment('1'), id('c', '9'))),
        // Published, but still not theirs to change.
        (Method::PUT, environment('8')),
        (Method::DELETE, environment('8')),
        (Method::DELETE, format!("{}/skills/{}", environment('8'), id('8', '9'))),
        (Method::DELETE, format!("{}/knowledge/all.md", environment('8'))),
        (Method::GET, format!("{base}/x")),
        (Method::DELETE, format!("{base}/x/apply")),
    ] {
        let (status, _) = send(method.clone(), path.clone(), everything.clone()).await;
        assert_eq!(status, 404, "{method} {path}");
    }
    // Nor can they add what is not theirs.
    for (items, item) in [("skills", id('8', '9')), ("rules", id('9', '9')), ("connectors", id('b', '9'))] {
        let (status, _) = send(Method::POST, format!("{}/{items}", environment('1')), json!({ "id": item })).await;
        assert_eq!(status, 404, "{items}");
    }

    // A copy of a template has all but the connectors.
    let (status, copy) = send(Method::POST, format!("{}/clone", environment('8')), json!({})).await;
    assert_eq!((status, &copy["data"]["name"]), (201, &json!("Template (Copy)")));
    let (_, copy) = send(Method::GET, format!("{base}/{}", copy["data"]["id"].as_str().unwrap()), Value::Null).await;
    assert_eq!(copy["data"]["skillRefs"], json!([id('8', '9')]));
    assert_eq!(copy["data"]["knowledge"][0]["content"], "For all");
    assert_eq!(copy["data"]["connectors"], json!([]));
    service.stop().await;
}

#[tokio::test]
async fn project_keys_are_kept_as_a_hash_and_not_made_by_viewers() {
    let Some(service) = seeded().await else { return };
    let path = format!("/projects/{PROJECT}/api-keys");
    let known = format!("{path}/d0000000-0000-4000-8000-000000000001");
    for (method, path) in [(Method::POST, &path), (Method::PATCH, &known), (Method::DELETE, &known)] {
        assert_eq!(service.send(method, path, "cici", json!({ "label": "x" })).await.0, 403);
    }
    assert_eq!(service.send(Method::DELETE, &format!("{path}/x"), "ani", Value::Null).await.0, 404);

    let (_, made) = service.send(Method::POST, &path, "ani", json!({ "tier": "server" })).await;
    let key = made["key"].as_str().unwrap();
    assert!(key.starts_with("dpk_s_") && key.len() == 38, "{key}");
    // What the connector proxy looks for.
    const FIND: &str = "
        SELECT key_prefix FROM project_api_keys WHERE key_hash = encode(sha256(convert_to($1, 'UTF8')), 'hex')";
    let found = service.db.one(FIND, &[key.into()]).await.unwrap().unwrap();
    assert_eq!(found["key_prefix"], key[..8]);
    service.stop().await;
}

#[tokio::test]
async fn the_sandbox_answers_what_the_original_failed_at() {
    let Some(service) = seeded().await else { return };
    let base = "/workspaces/10000000-0000-4000-8000-000000000001/sandbox";
    let send = async |method, path: &str, body| service.send(method, &format!("{base}{path}"), "ani", body).await;
    assert_eq!(send(Method::GET, "/audit?since=yesterday", Value::Null).await.0, 400);
    assert_eq!(send(Method::GET, "/audit?limit=-1", Value::Null).await.0, 200);
    for path in ["/rules/x", "/rules/99999999-0000-4000-8000-000000000000"] {
        assert_eq!(send(Method::PATCH, path, json!({})).await.0, 404);
        assert_eq!(send(Method::DELETE, path, Value::Null).await.0, 404);
    }
    // Made the same as another one.
    let rule = json!({ "rule_type": "tool", "pattern": "ls", "action": "deny" });
    let (status, made) = send(Method::POST, "/rules", rule).await;
    assert_eq!(status, 201);
    let path = format!("/rules/{}", made["data"]["id"].as_str().unwrap());
    assert_eq!(send(Method::PATCH, &path, json!({ "pattern": "bash" })).await.0, 409);
    service.stop().await;
}

/// Not compared with the original, because the times change from day to day.
#[tokio::test]
async fn credits_start_over_when_it_is_time() {
    let Some(service) = seeded().await else { return };
    let path = "/admin/users/00000000-0000-4000-8000-00000000000a/credits";
    let send = async |method, body| service.send(method, path, "dodi", body).await.1;
    let used = send(Method::GET, Value::Null).await;
    assert_eq!((&used["daily_remaining"], &used["monthly_remaining"]), (&json!(47), &json!(460)));

    service.db.all("UPDATE credit_balances SET daily_reset_at = now()", &[]).await.unwrap();
    let day = send(Method::GET, Value::Null).await;
    assert_eq!((&day["daily_remaining"], &day["monthly_remaining"]), (&json!(50), &json!(460)));
    assert_ne!(day["daily_reset_at"], used["daily_reset_at"]);
    assert_eq!(day["monthly_reset_at"], used["monthly_reset_at"]);

    let reset = send(Method::PATCH, json!({ "resetUsage": true })).await;
    assert_eq!(reset["balance"]["monthly_remaining"], 500);
    assert_ne!(reset["balance"]["monthly_reset_at"], used["monthly_reset_at"]);

    // Made anew from the plan when there is none.
    service.db.all("DELETE FROM credit_balances", &[]).await.unwrap();
    let made = send(Method::GET, Value::Null).await;
    assert_eq!((&made["daily_total"], &made["plan_type"]), (&json!(5), &json!("free")));
    service.stop().await;
}

#[tokio::test]
async fn only_those_who_may_see_a_project_see_its_traces() {
    let Some(service) = seeded().await else { return };
    let project = "/projects/20000000-0000-4000-8000-000000000001";
    for path in ["/traces", "/traces/e5000000-0000-4000-8000-000000000001", "/trace-stats"] {
        let path = format!("{project}{path}");
        assert_eq!(service.send(Method::GET, &path, "budi", Value::Null).await.0, 404, "{path}");
        assert_eq!(service.send(Method::GET, &path, "cici", Value::Null).await.0, 200, "{path}");
    }
    service.stop().await;
}

#[tokio::test]
async fn what_makes_no_sense_is_refused() {
    let Some(service) = seeded().await else { return };
    let user = "99999999-0000-4000-8000-000000000000";
    for (method, path, body, status) in [
        (Method::GET, "/admin/traces/search?user_id=x", Value::Null, 400),
        (Method::GET, "/admin/traces/search?from=x", Value::Null, 400),
        (Method::GET, "/projects/20000000-0000-4000-8000-000000000001/traces/x", Value::Null, 404),
        (Method::POST, "/admin/mfa/reset/x", Value::Null, 404),
        (Method::POST, "/admin/signups/x/deny", Value::Null, 404),
        (Method::POST, "/admin/signups/x/block", json!({}), 404),
        (Method::DELETE, "/admin/features/ai_chat/overrides/x", Value::Null, 404),
        (Method::POST, "/admin/features/ai_chat/overrides", json!({ "userId": user, "enabled": true }), 404),
        (Method::GET, "/admin/features/check/ai_chat?workspaceId=x", Value::Null, 200),
    ] {
        assert_eq!(service.send(method.clone(), path, "dodi", body).await.0, status, "{method} {path}");
    }
    service.stop().await;
}

#[tokio::test]
async fn admins_leave_a_record() {
    let Some(service) = seeded().await else { return };
    let user = "00000000-0000-4000-8000-00000000000a";
    let path = format!("/admin/mfa/reset/{user}");
    for address in ["203.0.113.7, 10.0.0.1", "nonsense"] {
        let request = service.request(Method::POST, &path).bearer_auth(token("dodi"));
        let response = request.header("x-forwarded-for", address).header("user-agent", "Uji").send().await.unwrap();
        assert_eq!(response.status(), 200);
    }
    service.send(Method::GET, "/admin/traces/0123456789abcdef0123", "dodi", Value::Null).await;

    const ACTIONS: &str = "
        SELECT actor_email, action, target_user_id, details, host(client_ip) AS ip, user_agent
        FROM admin_audit_log WHERE action = 'mfa.reset' ORDER BY id";
    let record = |ip: Value, had: bool| {
        json!({
            "actor_email": "dodi@example.com", "action": "mfa.reset", "target_user_id": user,
            "details": { "previouslyEnabled": had }, "ip": ip, "user_agent": "Uji",
        })
    };
    let actions = service.db.all(ACTIONS, &[]).await.unwrap();
    assert_eq!(actions, [record(json!("203.0.113.7"), true), record(Value::Null, false)]);
    let views = service.db.all("SELECT trace_id, reason, viewer_email FROM trace_view_audit", &[]).await.unwrap();
    let view = json!({ "trace_id": "0123456789abcdef0123", "reason": "detail_view", "viewer_email": "dodi@example.com" });
    assert_eq!(views, [view]);
    service.stop().await;
}

#[tokio::test]
async fn invites_do_not_take_a_role_away() {
    let Some(service) = seeded().await else { return };
    let workspace = "/workspaces/10000000-0000-4000-8000-000000000001";
    let link = |role: &'static str| {
        let path = format!("{workspace}/invite-link");
        let service = &service;
        async move { service.send(Method::POST, &path, "ani", json!({ "role": role })).await }
    };
    let accept = |user: &'static str, token: Value| {
        let service = &service;
        async move { service.send(Method::POST, "/workspaces/invite/accept", user, json!({ "token": token })).await }
    };
    let (status, viewer) = link("viewer").await;
    assert_eq!(status, 201);
    let token = viewer["data"]["token"].clone();
    assert_eq!(token.as_str().map(str::len), Some(64));

    for (user, role) in [("ani", "owner"), ("budi", "viewer"), ("budi", "viewer")] {
        let (status, joined) = accept(user, token.clone()).await;
        assert_eq!((status, &joined["data"]["member"]["role"]), (200, &json!(role)), "{user}");
        assert_eq!(joined["data"]["invite"]["accepted_at"], Value::Null);
    }
    let member = link("member").await.1["data"]["token"].clone();
    assert_eq!(accept("budi", member).await.1["data"]["member"]["role"], "member");
    service.stop().await;
}

#[tokio::test]
async fn a_workspace_always_has_an_owner() {
    let Some(service) = seeded().await else { return };
    let workspace = "/workspaces/10000000-0000-4000-8000-000000000001";
    let mine = json!({ "newOwnerId": "00000000-0000-4000-8000-00000000000a" });
    let path = format!("{workspace}/transfer");
    assert_eq!(service.send(Method::POST, &path, "ani", mine).await.0, 200);
    let members = service.send(Method::GET, &format!("{workspace}/members"), "ani", Value::Null).await.1;
    assert_eq!(members["data"][0]["email"], "ani@example.com");
    assert_eq!(members["data"][0]["role"], "owner");
    for path in ["/members/x", "/invites/x"] {
        let path = format!("{workspace}{path}");
        assert_eq!(service.send(Method::DELETE, &path, "ani", Value::Null).await.0, 404, "{path}");
    }
    service.stop().await;
}

#[tokio::test]
async fn visits_are_counted() {
    let Some(service) = seeded().await else { return };
    let project = "20000000-0000-4000-8000-000000000009";
    let read = |path: &'static str| {
        let path = format!("/analytics/projects/{project}{path}");
        let service = &service;
        async move { service.send(Method::GET, &path, "budi", Value::Null).await.1["data"].clone() }
    };
    service.db.all("DELETE FROM analytics_events", &[]).await.unwrap();
    let visit = |kind: &str, more: Value| {
        let mut event = json!({ "projectId": project, "sessionId": "s", "eventType": kind, "path": "/" });
        event.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        event
    };
    let body = json!({ "events": [
        visit("page_view", json!({})),
        visit("custom", json!({ "eventData": { "name": "beli" } })),
        visit("page_leave", json!({ "duration": 1200 })),
    ] });
    let response = service.request(Method::POST, "/analytics/track").body(body.to_string()).send().await.unwrap();
    assert_eq!(response.status(), 204);

    let overview = read("/overview").await;
    assert_eq!((&overview["pageViews"], &overview["avgDuration"]), (&json!(1), &json!(1200)));
    let days = read("/timeseries?range=7d").await;
    assert_eq!(days.as_array().map(Vec::len), Some(8));
    assert_eq!(days.as_array().unwrap().iter().map(|day| day["pageViews"].as_i64().unwrap()).sum::<i64>(), 1);
    // The original lost the names of events that came with others.
    assert_eq!(read("/events").await[0]["eventName"], "beli");
    assert!(read("/settings").await["trackingSnippet"].as_str().unwrap().contains(project));

    let script = service.request(Method::GET, "/analytics/script.js").send().await.unwrap();
    assert_eq!(script.headers()["content-type"], "application/javascript");
    assert!(!script.text().await.unwrap().contains("{{"));

    // Someone who leaves a page of another project does not change this one's.
    let mut other = visit("page_leave", json!({ "duration": 1 }));
    other["projectId"] = "20000000-0000-4000-8000-000000000001".into();
    service.request(Method::POST, "/analytics/track").json(&other).send().await.unwrap();
    assert_eq!(read("/overview").await["avgDuration"], 1200);

    for body in ["{", "null", "[]", r#"{"projectId":"x","sessionId":"s"}"#] {
        let request = service.request(Method::POST, "/analytics/track").header("content-type", "application/json");
        assert_eq!(request.body(body).send().await.unwrap().status(), 400, "{body}");
    }
    let mut last = 0;
    for _ in 0..100 {
        last = service.request(Method::POST, "/analytics/track").body("{").send().await.unwrap().status().as_u16();
    }
    assert_eq!(last, 429);
    service.stop().await;
}

#[tokio::test]
async fn listings_go_from_one_workspace_to_another() {
    let Some(service) = seeded().await else { return };
    let send = |method, path: &str, user: &'static str, body| {
        let (service, path) = (&service, path.to_owned());
        async move { service.send(method, &path, user, body).await }
    };
    const ONE: &str = "10000000-0000-4000-8000-000000000001";
    const TWO: &str = "10000000-0000-4000-8000-000000000002";
    let body = json!({
        "environmentId": "a0000000-0000-4000-8000-000000000001", "title": "Punya Ani", "slug": "punya-ani",
        "version": "1.0.0",
    });
    let (status, made) = send(Method::POST, "/marketplace/listings", "ani", body).await;
    assert_eq!(status, 201);
    let own = format!("/marketplace/listings/{}", made["data"]["listing"]["id"].as_str().unwrap());

    // Only its maker and admins see a draft. How connectors are reached stays private.
    let page = "/marketplace/listings/punya-ani";
    assert_eq!(service.request(Method::GET, page).send().await.unwrap().status(), 404);
    for (user, status) in [("budi", 404), ("ani", 200), ("dodi", 200)] {
        assert_eq!(send(Method::GET, page, user, Value::Null).await.0, status, "{user}");
    }
    let connector = &send(Method::GET, page, "ani", Value::Null).await.1["data"]["environment"]["connectors"][0];
    assert_eq!(connector["name"], "Mail");
    assert!(connector.get("server_args").is_none() && connector.get("server_url").is_none());

    assert_eq!(send(Method::POST, &format!("{own}/publish"), "budi", json!({})).await.0, 403);
    for format in ["doable.json.v1", "standards.zip.v1"] {
        let (status, built) = send(Method::POST, &format!("{own}/build"), "ani", json!({ "format": format })).await;
        assert_eq!((status, &built["data"]["format"]), (200, &json!(format)));
    }
    assert_eq!(send(Method::POST, &format!("{own}/publish"), "ani", json!({})).await.0, 200);
    let url = format!("{page}/bundle?format=standards.zip.v1");
    let response = service.request(Method::GET, &url).send().await.unwrap();
    assert_eq!(response.headers()["content-disposition"], "attachment; filename=\"punya-ani-1.0.0.zip\"");
    let zip = response.bytes().await.unwrap();
    assert!(zip.starts_with(b"PK"));

    let install = json!({ "workspaceId": TWO });
    let answers = tokio::join!(
        send(Method::POST, &format!("{own}/install"), "budi", install.clone()),
        send(Method::POST, &format!("{own}/install"), "budi", install),
    );
    let mut statuses = [answers.0.0, answers.1.0];
    statuses.sort();
    assert_eq!(statuses, [201, 409]);
    let count = |query: &'static str| {
        let db = service.db.clone();
        async move { db.one(query, &[]).await.unwrap().unwrap()["count"].as_i64().unwrap() }
    };
    const COPIES: &str = "
        SELECT count(*)::int FROM environments e JOIN environment_skill_refs s ON s.environment_id = e.id
          JOIN environment_rule_refs r ON r.environment_id = e.id JOIN environment_knowledge k ON k.environment_id = e.id
          JOIN environment_instructions i ON i.environment_id = e.id
        WHERE name = 'Punya Ani' AND workspace_id = '10000000-0000-4000-8000-000000000002'";
    assert_eq!(count(COPIES).await, 1);
    const INSTALLS: &str = "SELECT install_count AS count FROM marketplace_listings WHERE slug = 'punya-ani'";
    assert_eq!(count(INSTALLS).await, 1);
    let uninstall = format!("{own}/install?workspaceId={TWO}");
    assert_eq!(send(Method::DELETE, &uninstall, "budi", Value::Null).await.0, 200);
    assert_eq!(count(COPIES).await, 0);

    // The same file can be brought in by hand, also under the path the page uses.
    for path in [format!("/workspaces/{ONE}/environments"), format!("/marketplace/{ONE}/environments")] {
        let upload = |file: Vec<u8>| {
            let edge = "edge";
            let mut body = format!(
                "--{edge}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.zip\"\r\n\r\n"
            )
            .into_bytes();
            body.extend(file);
            body.extend(format!("\r\n--{edge}--\r\n").into_bytes());
            let request = service.request(Method::POST, &format!("{path}/import-bundle")).bearer_auth(token("ani"));
            request.header("content-type", format!("multipart/form-data; boundary={edge}")).body(body).send()
        };
        assert_eq!(upload(zip.to_vec()).await.unwrap().status(), 201);
        assert_eq!(upload(b"no zip".to_vec()).await.unwrap().status(), 400);
        assert_eq!(upload(vec![0; 17 << 20]).await.map_or(413, |answer| answer.status().as_u16()), 413);
    }

    // What a moderator took down stays down.
    let down = own.replace("/marketplace", "/admin/marketplace") + "/unpublish";
    assert_eq!(send(Method::POST, &down, "dodi", json!({})).await.0, 200);
    assert_eq!(send(Method::POST, &format!("{own}/publish"), "ani", json!({})).await.0, 403);
    service.stop().await;
}

#[tokio::test]
async fn environments_of_others_stay_closed() {
    let Some(service) = seeded().await else { return };
    let others = "a0000000-0000-4000-8000-000000000009";
    let export = format!("/workspaces/10000000-0000-4000-8000-000000000001/environments/{others}/export");
    assert_eq!(service.send(Method::GET, &export, "ani", Value::Null).await.0, 404);
    let path = "/projects/20000000-0000-4000-8000-000000000001/environment";
    let own = json!({ "environmentId": "a0000000-0000-4000-8000-000000000003" });
    for (user, body, status) in [
        ("ani", json!({ "environmentId": others }), 404),
        ("budi", own.clone(), 404),
        ("cici", own.clone(), 403),
        ("ani", own, 200),
    ] {
        assert_eq!(service.send(Method::PUT, path, user, body).await.0, status, "{user}");
    }
    assert_eq!(service.send(Method::GET, path, "budi", Value::Null).await.0, 404);
    service.stop().await;
}

#[tokio::test]
async fn remixes_copy_the_files_but_not_the_secrets() {
    let Some(service) = seeded().await else { return };
    let id = uuid::Uuid::new_v4();
    let files = [
        ("index.html", &b"<h1>"[..]),
        ("src/a.ts", b"a"),
        (".env.example", b"KEY="),
        (".env", b"KEY=1"),
        ("src/.env.local", b"KEY=2"),
        ("node_modules/x/index.js", b"x"),
        ("logo.txt", b"a\0b"),
        ("photo.png", b"\xff\xd8"),
    ];
    let root = service.write(&id.to_string(), &files);
    std::os::unix::fs::symlink("/etc/passwd", root.join("passwd")).unwrap();
    const PROJECT: &str = "
        WITH project AS (
          INSERT INTO projects (id, workspace_id, name, slug)
          VALUES ($1, '10000000-0000-4000-8000-000000000002', 'Buka', 'buka') RETURNING id
        )
        INSERT INTO public_projects (project_id, title) SELECT id, 'Buka' FROM project";
    service.db.all(PROJECT, params![id]).await.unwrap();

    let path = format!("/community/{id}/remix");
    let (status, answer) = service.send(Method::POST, &path, "ani", json!({})).await;
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!((status, &answer["data"]["filesCopied"]), (201, &json!(3)), "{answer}");
    let copy = answer["data"]["projectId"].as_str().unwrap();
    const FILES: &str = "SELECT file_path FROM project_files WHERE project_id = $1 ORDER BY file_path COLLATE \"C\"";
    let files = service.db.all(FILES, params![copy]).await.unwrap();
    let files: Vec<_> = files.iter().map(|file| file["file_path"].as_str().unwrap()).collect();
    assert_eq!(files, [".env.example", "index.html", "src/a.ts"]);

    // Nothing is left of a copy that had no files.
    assert_eq!(service.send(Method::POST, &path, "ani", json!({})).await.0, 400);
    let left = service.db.one("SELECT count(*)::int FROM projects WHERE name = 'Remix of Buka'", &[]).await.unwrap();
    assert_eq!(left.unwrap()["count"], 1);

    // Cici can only view the workspace.
    let share = "/community/20000000-0000-4000-8000-000000000001/share";
    assert_eq!(service.send(Method::POST, share, "cici", json!({ "title": "x" })).await.0, 404);
    service.stop().await;
}

#[tokio::test]
async fn payments_count_once_and_only_when_paid() {
    use std::sync::{Arc, Mutex};

    use axum::{Router, body::Bytes, extract::{Request, State}};

    const W: &str = "10000000-0000-4000-8000-000000000001";
    type Seen = Arc<Mutex<Vec<String>>>;
    async fn answer(State(seen): State<Seen>, request: Request) -> axum::Json<Value> {
        assert_eq!(request.headers()["authorization"], "Bearer sk_test");
        let path = format!("{} {}", request.method(), request.uri().path());
        let body: Bytes = axum::body::to_bytes(request.into_body(), 10_000).await.unwrap();
        seen.lock().unwrap().push(format!("{path} {}", String::from_utf8_lossy(&body)));
        axum::Json(json!({ "id": "cus_1", "url": "https://pay.example/1" }))
    }
    let seen = Seen::default();
    let Some(service) = Service::with_stripe(Router::new().fallback(answer).with_state(seen.clone())).await else {
        return;
    };
    service.seed().await;

    let body = json!({ "workspaceId": W, "planId": "pro" });
    let (status, answer) = service.send(Method::POST, "/billing/subscribe", "ani", body).await;
    assert_eq!((status, &answer["data"]["url"]), (200, &json!("https://pay.example/1")));
    {
        let seen = seen.lock().unwrap();
        assert!(seen[0].starts_with("POST /v1/customers email=ani%40"), "{seen:?}");
        assert!(seen[1].contains("customer=cus_1&mode=subscription&line_items%5B0%5D%5Bprice%5D=price_pro"));
        assert!(seen[1].contains(&format!("subscription_data%5Bmetadata%5D%5BworkspaceId%5D={W}")));
    }
    let yearly = json!({ "workspaceId": W, "planId": "pro", "interval": "yearly" });
    assert_eq!(service.send(Method::POST, "/billing/subscribe", "ani", yearly).await.0, 400);

    let event = |kind: &str, object: Value| {
        let body = json!({ "type": kind, "data": { "object": object } }).to_string();
        let time = std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs();
        let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, common::STRIPE_SECRET.as_bytes());
        let sum = hex::encode(aws_lc_rs::hmac::sign(&key, format!("{time}.{body}").as_bytes()));
        let request = service.request(Method::POST, "/billing/webhook");
        let request = request.header("stripe-signature", format!("t={time},v1={sum}")).body(body);
        async move { assert_eq!(request.send().await.unwrap().status(), 200) }
    };
    let state = async || {
        let path = format!("/billing/balance?workspaceId={W}");
        let balance = service.send(Method::GET, &path, "ani", Value::Null).await.1;
        let path = format!("/billing/subscription?workspaceId={W}");
        let subscription = service.send(Method::GET, &path, "ani", Value::Null).await.1;
        json!([
            balance["data"]["topupRemaining"], balance["data"]["planType"],
            subscription["data"]["plan"], subscription["data"]["status"],
        ])
    };
    let before = state().await[0].as_i64().unwrap();

    let session = |paid: &str| {
        let metadata = json!({ "workspaceId": W, "type": "top_up", "credits": "100" });
        json!({ "id": "cs_1", "payment_status": paid, "metadata": metadata })
    };
    event("checkout.session.completed", session("unpaid")).await;
    assert_eq!(state().await[0], before);
    event("checkout.session.async_payment_succeeded", session("paid")).await;
    event("checkout.session.async_payment_succeeded", session("paid")).await;
    assert_eq!(state().await[0], before + 100);
    let path = format!("/billing/topup/history?workspaceId={W}");
    assert_eq!(service.send(Method::GET, &path, "ani", Value::Null).await.1["total"], 1);

    let subscription = |id: &str, status: &str| {
        let period = json!({ "price": { "id": "price_pro" }, "current_period_start": 1, "current_period_end": 2 });
        json!({
            "id": id, "customer": "cus_1", "status": status, "items": { "data": [period] },
            "metadata": { "workspaceId": W }, "cancel_at": null, "canceled_at": null,
        })
    };
    event("customer.subscription.created", subscription("sub_1", "incomplete")).await;
    assert_eq!(state().await.as_array().unwrap()[1..], [json!("free"), json!("free"), json!("incomplete")]);
    event("customer.subscription.updated", subscription("sub_1", "active")).await;
    assert_eq!(state().await.as_array().unwrap()[1..], [json!("pro"), json!("pro"), json!("active")]);
    // The end of an older one changes nothing.
    event("customer.subscription.deleted", subscription("sub_0", "canceled")).await;
    assert_eq!(state().await[2], "pro");
    assert_eq!(service.send(Method::POST, "/billing/cancel", "ani", json!({ "workspaceId": W })).await.0, 200);
    assert!(seen.lock().unwrap().last().unwrap().starts_with("DELETE /v1/subscriptions/sub_1"));
    event("customer.subscription.deleted", subscription("sub_1", "canceled")).await;
    assert_eq!(state().await.as_array().unwrap()[1..], [json!("free"), json!("free"), json!("canceled")]);

    let forged = service.request(Method::POST, "/billing/webhook").header("stripe-signature", "t=1,v1=00");
    assert_eq!(forged.body("{}").send().await.unwrap().status(), 400);
    service.stop().await;
}

#[tokio::test]
async fn domains_are_served_once_they_are_found() {
    let Some(service) = seeded().await else { return };
    service.db.all("UPDATE workspaces SET plan = 'business'", &[]).await.unwrap();
    let own = "/domains/project/20000000-0000-4000-8000-000000000009";
    let add = |user, domain: &str| service.send(Method::POST, own, user, json!({ "domain": domain }));
    assert_eq!(add("ani", "a.example.com").await.0, 403);
    for (domain, status) in [
        ("a b.example.com", 400),
        ("x.sites.example", 400),
        ("toko.example.com", 409),
        (" LocalHost.localdomain ", 201),
        ("localhost.localdomain", 409),
    ] {
        assert_eq!(add("budi", domain).await.0, status, "{domain}");
    }
    let config = || std::fs::read_to_string(&service.caddyfile).unwrap_or_default();

    // Not published yet, so nothing to serve.
    let unpublished = "/domains/project/20000000-0000-4000-8000-000000000001";
    let body = json!({ "domain": "a.example.com" });
    assert_eq!(service.send(Method::POST, unpublished, "ani", body).await.0, 400);
    let missing = "/domains/e9000000-0000-4000-8000-000000000002/verify";
    let (status, answer) = service.send(Method::POST, missing, "ani", Value::Null).await;
    assert_eq!((status, &answer["data"]["status"]), (200, &json!("pending")));
    assert_eq!(service.send(Method::POST, missing, "budi", Value::Null).await.0, 403);
    assert_eq!(config(), "");

    // Whether it can be found depends on the machine, so take a sure one.
    const SURE: &str = "
        UPDATE custom_domains SET domain = 'localhost' WHERE domain = 'localhost.localdomain' RETURNING id";
    let id = service.db.one(SURE, &[]).await.unwrap().unwrap()["id"].as_str().unwrap().to_owned();
    let (_, answer) = service.send(Method::POST, &format!("/domains/{id}/verify"), "budi", Value::Null).await;
    assert_eq!(answer["data"]["status"], "active");
    assert!(config().contains("@cd_localhost host localhost\n") && config().contains("host toko.example.com\n"));
    assert!(config().contains("/sites/t-toko-dua/live"));
    assert!(config().contains(r"^([a-z0-9][-a-z0-9]*)\.sites\.example$"));
    assert_eq!(service.send(Method::DELETE, &format!("/domains/{id}"), "budi", Value::Null).await.0, 200);
    assert!(!config().contains("host localhost") && config().contains("host toko.example.com"));
    service.stop().await;
}

#[tokio::test]
async fn keys_go_to_their_service_and_nowhere_else() {
    use axum::{Json, Router, http::{HeaderMap, StatusCode}, response::Redirect, routing::{get, post}};

    const W: &str = "10000000-0000-4000-8000-000000000001";
    let bearer = |headers: &HeaderMap| headers.get("authorization").map(|value| value.to_str().unwrap().to_owned());
    let models = move |headers: HeaderMap| async move {
        if bearer(&headers).as_deref() != Some("Bearer good") {
            return (StatusCode::UNAUTHORIZED, Json(json!({ "error": { "message": "No such key" } })));
        }
        (StatusCode::OK, Json(json!({ "data": [{ "id": "b" }, { "id": "a", "context_length": 9 }, { "id": "b" }] })))
    };
    let user = move |headers: HeaderMap| async move {
        match bearer(&headers).as_deref() {
            Some("Bearer down") => (StatusCode::BAD_GATEWAY, Json(json!({}))),
            Some("Bearer gone") => (StatusCode::UNAUTHORIZED, Json(json!({}))),
            _ => (StatusCode::OK, Json(json!({ "login": "octo", "id": 7 }))),
        }
    };
    let other = common::listen("127.0.0.1:0", Router::new().fallback(|| async { "{}" })).await;
    let away = format!("http://{other}/models");
    let stub = Router::new()
        .route("/v1/models", get(models))
        .route("/away/v1/models", get(move || async move { Redirect::temporary(&away) }))
        .route("/chat/chat/completions", post(|| async { "{}" }))
        .route("/user", get(user));
    let stub = format!("http://{}", common::listen("127.0.0.1:0", stub).await);
    let Some(service) = Service::with_github(&stub).await else { return };
    service.seed().await;
    let base = format!("/workspaces/{W}/ai-settings");

    let trial = async |body: Value| {
        service.send(Method::POST, "/ai/providers/test-connection", "cici", body).await.1["data"].clone()
    };
    let good = trial(json!({ "type": "openai", "baseUrl": format!("{stub}/v1/"), "apiKey": "good" })).await;
    assert_eq!((&good["ok"], good["models"].as_array().unwrap().len()), (&json!(true), 3));
    let bad = trial(json!({ "type": "openai", "baseUrl": format!("{stub}/v1"), "apiKey": "bad" })).await;
    assert_eq!((&bad["ok"], &bad["error"]), (&json!(false), &json!("No such key")));
    let away = trial(json!({ "type": "anthropic", "baseUrl": format!("{stub}/away"), "apiKey": "good" })).await;
    assert_eq!(away["error"], "HTTP 307 Temporary Redirect");
    // This one is known to have no list, so it is asked something.
    let silent = json!({ "type": "openai", "baseUrl": format!("{stub}/chat"), "apiKey": "k", "presetId": "minimax" });
    let silent = trial(silent).await;
    assert!(silent["ok"] == true && !silent["models"].as_array().unwrap().is_empty(), "{silent}");

    let new = json!({ "label": "x", "providerType": "openai", "baseUrl": format!("{stub}/v1"), "apiKey": "good" });
    let (status, added) = service.send(Method::POST, &format!("{base}/providers"), "cici", new).await;
    assert_eq!(status, 201);
    assert!(!added.to_string().contains("encrypted"), "{added}");
    let provider = format!("{base}/providers/{}", added["data"]["id"].as_str().unwrap());
    let checked = service.send(Method::POST, &format!("{provider}/validate"), "cici", Value::Null).await.1;
    assert_eq!(checked["data"]["healthStatus"], "healthy");
    let known = service.send(Method::GET, &format!("{provider}/models"), "cici", Value::Null).await.1;
    assert_eq!((&known["data"]["models"][0]["id"], &known["data"]["models"][0]["contextWindow"]), (&json!("a"), &json!(9)));
    assert!(known["data"]["cachedAt"].is_string());
    assert_eq!(service.send(Method::GET, &format!("{provider}/models"), "ani", Value::Null).await.0, 404);

    // Without the runtime, nobody knows whether there is Copilot. GitHub's word is enough then.
    let accounts = format!("{base}/copilot-accounts");
    let account = |token: &str| json!({ "label": "x", "githubToken": token });
    assert_eq!(service.send(Method::POST, &accounts, "cici", account("gone")).await.0, 400);
    let (status, added) = service.send(Method::POST, &accounts, "cici", account("fine")).await;
    assert_eq!((status, &added["data"]["github_login"]), (201, &json!("octo")));
    assert_eq!(service.send(Method::POST, &accounts, "cici", account("fine")).await.0, 409);
    let account = format!("{accounts}/{}", added["data"]["id"].as_str().unwrap());
    let state = async |token: &str| {
        service.send(Method::PATCH, &account, "cici", json!({ "githubToken": token })).await;
        let checked = service.send(Method::POST, &format!("{account}/validate"), "cici", Value::Null).await.1;
        assert_eq!(checked["data"]["valid"], false);
        let list = service.send(Method::GET, &accounts, "cici", Value::Null).await.1;
        list["data"].as_array().unwrap().iter().find(|row| row["id"] == added["data"]["id"]).unwrap()["is_valid"].clone()
    };
    assert_eq!(state("down").await, true);
    assert_eq!(state("gone").await, false);
    service.stop().await;
}

#[tokio::test]
async fn providers_are_only_chosen_in_their_own_workspace() {
    let Some(service) = seeded().await else { return };
    const BASE: &str = "/workspaces/10000000-0000-4000-8000-000000000001/ai-settings";
    let put = async |path: &str, user: &str, body: Value| {
        service.send(Method::PUT, &format!("{BASE}/{path}"), user, body).await
    };
    // Of the second workspace.
    let theirs = json!({ "providerId": "e2000000-0000-4000-8000-000000000002" });
    assert_eq!(put("user-preferences", "cici", theirs.clone()).await.0, 400);
    let member = "user-allocations/00000000-0000-4000-8000-00000000000c";
    assert_eq!(put(member, "ani", theirs).await.0, 400);
    let theirs = json!({ "enforcedCopilotAccountId": "e1000000-0000-4000-8000-000000000002" });
    assert_eq!(put("defaults", "ani", theirs).await.0, 400);

    // What is not mentioned stays.
    let forced = json!({ "enforceAi": true, "enforcedModel": "only" });
    assert_eq!(put("defaults", "ani", forced).await.0, 200);
    let kept = put("defaults", "ani", json!({ "defaultFrameworkId": "astro" })).await.1;
    assert_eq!((&kept["data"]["enforce_ai"], &kept["data"]["enforced_model"]), (&json!(true), &json!("only")));
    service.stop().await;
}

#[tokio::test]
async fn versions_and_problems_are_of_one_project() {
    let Some(service) = seeded().await else { return };
    const VERSION: &str = "f1000000-0000-4000-8000-000000000001";
    const SHOP: &str = "/projects/20000000-0000-4000-8000-000000000001";
    const SECRET: &str = "/projects/20000000-0000-4000-8000-000000000009";
    let files: [(&str, &[u8]); 3] = [("package.json", b"{}"), (".env", b"KEY=1"), ("a.txt", b"now")];
    for project in [SHOP, SECRET] {
        service.write(project.rsplit('/').next().unwrap(), &files);
    }
    let send = async |method: Method, path: String, user: &str| {
        service.send(method, &path, user, json!({ "bookmarked": true })).await.0
    };
    for path in ["versions".to_owned(), format!("versions/{VERSION}"), "security/results".into()] {
        assert_eq!(send(Method::GET, format!("{SECRET}/{path}"), "ani").await, 404, "{path}");
    }
    assert_eq!(send(Method::GET, format!("{SHOP}/versions/{VERSION}"), "ani").await, 404);
    assert_eq!(send(Method::PATCH, format!("{SHOP}/versions/{VERSION}/bookmark"), "ani").await, 404);
    assert_eq!(send(Method::POST, format!("{SHOP}/versions/{VERSION}/restore"), "ani").await, 404);
    let problem = "security/dismiss/f3000000-0000-4000-8000-000000000001";
    assert_eq!(send(Method::POST, format!("{SHOP}/{problem}"), "ani").await, 404);
    // Cici can only look.
    assert_eq!(send(Method::GET, format!("{SHOP}/versions"), "cici").await, 200);
    for path in ["versions", "versions/undo", "security/scan"] {
        assert_eq!(send(Method::POST, format!("{SHOP}/{path}"), "cici").await, 403, "{path}");
    }

    // Snapshots leave secrets alone.
    let (_, version) = service.send(Method::POST, &format!("{SECRET}/versions"), "budi", Value::Null).await;
    let path = format!("{SECRET}/versions/{}", version["data"]["id"].as_str().unwrap());
    let kept = service.send(Method::GET, &path, "budi", Value::Null).await.1;
    let names: Vec<_> = kept["data"]["snapshot_data"]["files"].as_array().unwrap().iter().map(|file| &file["path"]).collect();
    assert_eq!(names, ["a.txt", "package.json"]);
    assert_eq!(send(Method::POST, format!("{SECRET}/versions/{VERSION}/restore"), "budi").await, 201);
    let read = |name: &str| std::fs::read_to_string(service.projects.join(&SECRET[10..]).join(name)).unwrap();
    assert_eq!((read(".env"), read("a.txt"), read("b/B.txt")), ("KEY=1".into(), "a".into(), "b".into()));
    service.stop().await;
}

#[tokio::test]
async fn projects_start_as_a_template_and_tell_the_ai() {
    let Some(service) = seeded().await else { return };
    const SHOP: &str = "20000000-0000-4000-8000-000000000001";
    let context = |project: &str, name: &str| format!("/projects/{project}/context/{name}");

    // Cici can only look, and Budi is of another workspace.
    let file = json!({ "content": "mine" });
    for (user, status) in [("cici", 403), ("budi", 404)] {
        for method in [Method::PUT, Method::POST, Method::DELETE] {
            assert_eq!(service.send(method, &context(SHOP, "a.md"), user, file.clone()).await.0, status, "{user}");
        }
        let fill = json!({ "projectId": SHOP });
        assert_eq!(service.send(Method::POST, "/templates/blog/scaffold", user, fill).await.0, status, "{user}");
    }
    assert_eq!(service.send(Method::GET, &context(SHOP, ""), "cici", Value::Null).await.0, 200);
    assert_eq!(service.send(Method::GET, &context(SHOP, ""), "budi", Value::Null).await.0, 404);
    assert_eq!(service.send(Method::GET, &context(SHOP, "identity.md"), "budi", Value::Null).await.0, 404);

    let start = json!({ "projectName": "My \"Shop\"", "workspaceId": "10000000-0000-4000-8000-000000000001" });
    let (status, made) = service.send(Method::POST, "/templates/todo-app/use", "ani", start).await;
    assert_eq!(status, 201, "{made}");
    let id = made["data"]["projectId"].as_str().unwrap();
    let folder = service.projects.join(id);
    assert!(std::fs::read_to_string(folder.join("package.json")).unwrap().contains(r#""name": "my-shop""#));
    assert!(std::fs::read_to_string(folder.join(".gitignore")).unwrap().contains(".env"));
    let (_, versions) = service.send(Method::GET, &format!("/projects/{id}/versions"), "ani", Value::Null).await;
    assert_eq!(versions["data"][0]["description"], "Initial commit", "{versions}");
    // Everything is there as text, too.
    let count = "SELECT count(*)::int AS files FROM project_files WHERE project_id = $1 AND file_path NOT LIKE '.doable/%'";
    assert_eq!(service.db.one(count, params![id]).await.unwrap().unwrap()["files"], 13);

    // Many who look at once make one set of files.
    let path = context(SHOP, "");
    let looks = (0..8).map(|_| service.send(Method::GET, &path, "ani", Value::Null));
    let looks = futures_util::future::join_all(looks).await;
    assert!(looks.iter().all(|look| look == &looks[0] && look.0 == 200));
    service.stop().await;
}

/// Takes one letter, like a server of one's own without TLS.
async fn take_letter(listener: tokio::net::TcpListener) -> String {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (stream, _) = listener.accept().await.unwrap();
    let mut stream = BufReader::new(stream);
    stream.write_all(b"220 hello\r\n").await.unwrap();
    let (mut all, mut line, mut letter) = (String::new(), String::new(), false);
    while stream.read_line(&mut line).await.unwrap() > 0 {
        let answer = match line.split_whitespace().next().unwrap_or_default() {
            "." => "250 taken\r\n",
            _ if letter => "",
            "EHLO" => "250-hello\r\n250 AUTH PLAIN\r\n",
            "AUTH" => "235 fine\r\n",
            "DATA" => "354 go on\r\n",
            "QUIT" => "221 bye\r\n",
            _ => "250 fine\r\n",
        };
        letter = line != ".\r\n" && (letter || line.starts_with("DATA"));
        all.push_str(&line);
        line.clear();
        stream.write_all(answer.as_bytes()).await.unwrap();
    }
    all
}

#[tokio::test]
async fn letters_are_sent_and_tried_again() {
    use axum::{Json, Router, body::Bytes, http::HeaderMap, routing::{get, post}};
    use base64::Engine;
    let (sender, mut sent) = tokio::sync::mpsc::channel::<Value>(8);
    let (first, second) = (sender.clone(), sender);
    let service = Router::new()
        .route("/domains", get(|| async { "{}" }))
        .route("/emails", post(move |headers: HeaderMap, Json(letter): Json<Value>| async move {
            assert_eq!(headers["authorization"], "Bearer re_key");
            let status = if letter["to"][0] == "bad@example.com" { 422 } else { 200 };
            first.send(letter).await.unwrap();
            (axum::http::StatusCode::from_u16(status).unwrap(), "{}")
        }))
        .route("/token", post(|form: Bytes| async move {
            let form = String::from_utf8(form.to_vec()).unwrap();
            assert!(form.contains("client_secret=google-secret"), "{form}");
            Json(json!({ "access_token": "access", "refresh_token": "refresh" }))
        }))
        .route("/gmail/v1/users/me/profile", get(|| async { Json(json!({ "emailAddress": "dodi@gmail.example" })) }))
        .route("/gmail/v1/users/me/messages/send", post(move |headers: HeaderMap, Json(letter): Json<Value>| async move {
            assert_eq!(headers["authorization"], "Bearer access");
            second.send(letter).await.unwrap();
            "{}"
        }));
    let url = format!("http://{}", common::listen("127.0.0.1:0", service).await);
    let Some(service) = Service::with_github(&url).await else { return };
    service.seed().await;
    service.db.all("UPDATE workspaces SET plan = 'pro'", &[]).await.unwrap();
    service.db.all("TRUNCATE email_queue", &[]).await.unwrap();
    let work = tokio::spawn(mail::work(service.app.clone().unwrap()));
    let state = async |to: &str| {
        for _ in 0..100 {
            const QUERY: &str = "SELECT status, attempts, last_error FROM email_queue WHERE to_address = $1";
            let row = service.db.one(QUERY, params![to]).await.unwrap().unwrap();
            if !["pending", "processing"].contains(&row["status"].as_str().unwrap()) {
                return row;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("nothing became of the letter to {to}")
    };
    let configure = async |provider: &str, credentials: Value| {
        let body = json!({ "provider": provider, "label": "x", "fromAddress": "Doable <d@example.com>", "credentials": credentials });
        assert_eq!(service.send(Method::POST, "/admin/email/config", "dodi", body).await.0, 201);
    };
    let invites = "/workspaces/10000000-0000-4000-8000-000000000001/invites";
    let invite = async |to: &str| {
        let (status, body) = service.send(Method::POST, invites, "ani", json!({ "email": to, "role": "member" })).await;
        assert_eq!(status, 201, "{body}");
        body["data"]["token"].as_str().unwrap().to_owned()
    };

    configure("resend", json!({ "apiKey": "re_key" })).await;
    assert_eq!(service.send(Method::POST, "/admin/email/verify", "dodi", Value::Null).await.1["verified"], true);
    let token = invite("New@example.com").await;
    let letter = sent.recv().await.unwrap();
    assert_eq!((&letter["from"], &letter["to"][0]), (&json!("Doable <d@example.com>"), &json!("New@example.com")));
    assert_eq!(letter["subject"], "You're invited to join One on Doable");
    assert!(letter["html"].as_str().unwrap().contains(&format!("http://localhost:3000/invite/{token}")));
    assert_eq!(state("New@example.com").await["status"], "sent");
    invite("bad@example.com").await;
    let failed = state("bad@example.com").await;
    assert_eq!((&failed["status"], &failed["attempts"]), (&json!("failed"), &json!(1)));
    assert!(failed["last_error"].as_str().unwrap().contains("422"));

    // Google sends the admin back, without a token of ours.
    let (_, answer) = service.send(Method::GET, "/admin/email/google/auth-url", "dodi", Value::Null).await;
    let consent = reqwest::Url::parse(answer["url"].as_str().unwrap()).unwrap();
    let state_of = |url: &reqwest::Url| url.query_pairs().find(|(name, _)| name == "state").unwrap().1.into_owned();
    let given = state_of(&consent);
    let client = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let back = async |state: &str| {
        let url = format!("http://{}/admin/email/google/callback?code=x&state={state}", service.address());
        client.get(url).send().await.unwrap()
    };
    assert_eq!(back("00000000-0000-4000-8000-00000000000d").await.status(), 400);
    assert_eq!(back(&given.replace("000d.", "000a.")).await.status(), 400);
    let answer = back(&given).await;
    assert_eq!(answer.status(), 303);
    assert_eq!(answer.headers()["location"], "http://localhost:3000/admin?tab=email&gmail=connected");
    assert_eq!(service.send(Method::POST, "/admin/email/test", "dodi", Value::Null).await.0, 200);
    let raw = loop {
        // The one that failed was seen as well.
        if let Some(raw) = sent.recv().await.unwrap()["raw"].as_str() {
            break base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw).unwrap();
        }
    };
    let raw = String::from_utf8(raw).unwrap();
    assert!(raw.contains("From: Doable <dodi@gmail.example>") && raw.contains("To: dodi@example.com"), "{raw}");
    assert_eq!(state("dodi@example.com").await["status"], "sent");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let letter = tokio::spawn(take_letter(listener));
    configure("smtp", json!({ "host": "127.0.0.1", "port": port, "user": "me", "pass": "secret" })).await;
    invite("smtp@example.com").await;
    assert_eq!(state("smtp@example.com").await["status"], "sent");
    let letter = letter.await.unwrap();
    let login = base64::engine::general_purpose::STANDARD.encode("\0me\0secret");
    assert!(letter.contains(&format!("AUTH PLAIN {login}")) && letter.contains("RCPT TO:<smtp@example.com>"), "{letter}");
    assert!(letter.contains("Subject: You're invited to join One on Doable"), "{letter}");
    work.abort();
    service.stop().await;
}

#[tokio::test]
async fn projects_stay_in_their_workspace() {
    let Some(service) = seeded().await else { return };
    let budi = ANI.replace("0a", "0b");
    let run = async |query: &'static str| service.db.all(query, &[]).await.unwrap();
    let path = |rest: &str| format!("/projects/{PROJECT}{rest}");
    let send = async |method: Method, path: String, user: &str, body: Value| service.send(method, &path, user, body).await;

    // A folder or a provider of another workspace.
    let folder = json!({ "folderId": "30000000-0000-4000-8000-000000000009" });
    assert_eq!(send(Method::PATCH, path(""), "ani", folder.clone()).await.0, 400);
    assert_eq!(send(Method::POST, path("/move"), "ani", folder).await.0, 400);
    let provider = json!({ "embeddingProviderId": "e2000000-0000-4000-8000-000000000002" });
    assert_eq!(send(Method::PUT, path("/ai-settings"), "ani", provider).await.0, 400);
    // Cici can only view the workspace.
    assert_eq!(send(Method::POST, path("/move"), "cici", json!({ "folderId": null })).await.0, 403);

    // A member gives no more than they have.
    run("UPDATE workspace_members SET role = 'member' WHERE user_id::text LIKE '%c'").await;
    let add = |role: &str| json!({ "email": "BUDI@example.com", "role": role });
    assert_eq!(send(Method::POST, path("/collaborators"), "cici", add("owner")).await.0, 403);
    assert_eq!(send(Method::POST, path("/collaborators"), "cici", add("viewer")).await.0, 201);
    assert_eq!(send(Method::GET, path(""), "budi", Value::Null).await.0, 200);
    assert_eq!(send(Method::PATCH, path(""), "budi", json!({ "name": "x" })).await.0, 403);
    let (_, shared) = send(Method::GET, "/projects/shared".into(), "budi", Value::Null).await;
    assert_eq!(shared["pagination"]["total"], 1);
    run("UPDATE workspace_members SET role = 'viewer' WHERE user_id::text LIKE '%c'").await;
    assert_eq!(send(Method::DELETE, path(&format!("/collaborators/{budi}")), "cici", Value::Null).await.0, 403);
    assert_eq!(send(Method::DELETE, path(&format!("/collaborators/{budi}")), "ani", Value::Null).await.0, 200);

    // A link that was opened, and is closed again.
    assert_eq!(send(Method::PATCH, path(""), "ani", json!({ "visibility": "public" })).await.0, 200);
    assert_eq!(send(Method::POST, path("/view"), "budi", Value::Null).await.0, 200);
    assert_eq!(send(Method::PATCH, path(""), "ani", json!({ "visibility": "private" })).await.0, 200);
    assert_eq!(send(Method::DELETE, path(&format!("/collaborators/{budi}")), "ani", Value::Null).await.0, 200);
    let (_, shared) = send(Method::GET, "/projects/shared".into(), "budi", Value::Null).await;
    assert_eq!(shared["pagination"]["total"], 0, "{shared}");

    // The same name twice, by two people at once.
    let body = json!({ "name": "Kue", "workspaceId": "10000000-0000-4000-8000-000000000001" });
    let make = || send(Method::POST, "/projects".into(), "ani", body.clone());
    let (one, two) = tokio::join!(make(), make());
    assert_eq!([one.0, two.0], [201; 2]);
    assert_ne!(one.1["data"]["slug"], two.1["data"]["slug"]);

    // A copy has the files.
    let root = service.write(PROJECT, &[("src/a.ts", b"a"), (".env", b"KEY=1")]);
    let (status, copy) = send(Method::POST, path("/duplicate"), "ani", Value::Null).await;
    assert_eq!((status, &copy["data"]["name"]), (201, &json!("Shop (Copy)")), "{copy}");
    const FILES: &str = "SELECT file_path FROM project_files WHERE project_id = $1";
    let files = service.db.all(FILES, params![copy["data"]["id"].as_str()]).await.unwrap();
    assert_eq!(files, [json!({ "file_path": "src/a.ts" })]);

    // What was used stays when the project goes.
    run("
        INSERT INTO ai_usage_daily (date, user_id, workspace_id, project_id, provider, model, request_count)
        SELECT '2026-01-01', '00000000-0000-4000-8000-00000000000a', '10000000-0000-4000-8000-000000000001', project::uuid,
          'copilot', model, count
        FROM (VALUES (NULL, 'x', 1), ('20000000-0000-4000-8000-000000000001', 'x', 2),
          ('20000000-0000-4000-8000-000000000001', 'y', 4)) AS given (project, model, count)").await;
    assert_eq!(send(Method::DELETE, path(""), "dodi", Value::Null).await.0, 200);
    let used = run("SELECT model, request_count, project_id FROM ai_usage_daily ORDER BY model").await;
    let row = |model: &str, count: i32| json!({ "model": model, "request_count": count, "project_id": null });
    assert_eq!(used, [row("x", 3), row("y", 4)]);
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        if !root.exists() {
            break;
        }
    }
    assert!(!root.exists());
    service.stop().await;
}

/// They were saved as text, which the original could not read back.
#[tokio::test]
async fn limits_of_a_project_are_kept_as_numbers() {
    let Some(service) = seeded().await else { return };
    let path = |rest: &str| format!("/projects/{PROJECT}{rest}");
    let body = json!({ "rateLimitPerMinute": 7 });
    assert_eq!(service.send(Method::PUT, &path("/connector-settings"), "ani", body).await.0, 200);
    let body = json!({ "modelAllowlist": ["a"], "budgetTokens": 5 });
    assert_eq!(service.send(Method::PUT, &path("/ai-settings"), "ani", body).await.0, 200);
    let kept = service.db.one("
        SELECT connector_settings -> 'rateLimitPerMinute' AS most, model_allowlist AS models
        FROM projects p JOIN project_ai_settings s ON s.project_id = p.id", &[]).await.unwrap();
    assert_eq!(kept.unwrap(), json!({ "most": 7, "models": ["a"] }));

    // An app says who its users are, and a spreadsheet would run this.
    const USE: &str = "
        INSERT INTO ai_usage_log (user_id, workspace_id, project_id, provider, model, app_user_id, is_runtime, total_tokens)
        VALUES ($1, '10000000-0000-4000-8000-000000000001', $2, 'x', 'a,\"b\"', '=1+1', true, 9)";
    service.db.all(USE, params![ANI, PROJECT]).await.unwrap();
    let request = service.request(Method::GET, &path("/ai-usage.csv?period=today")).bearer_auth(token("ani"));
    let text = request.send().await.unwrap().text().await.unwrap();
    assert!(text.contains(r#",,"a,""b""",x,,,9,,,,"'=1+1""#), "{text}");
    let (_, used) = service.send(Method::GET, &path("/ai-settings/usage"), "ani", Value::Null).await;
    assert_eq!(used["data"]["tokensUsed"], 9);

    // The token opens the connectors, and nothing here.
    let (_, given) = service.send(Method::POST, &path("/connector-proxy-token"), "ani", Value::Null).await;
    let request = service.request(Method::GET, "/projects").bearer_auth(given["token"].as_str().unwrap());
    assert_eq!(request.send().await.unwrap().status(), 401);
    service.stop().await;
}

#[tokio::test]
async fn files_of_a_project_are_for_those_who_can_change_it() {
    let Some(service) = seeded().await else { return };
    let path = |rest: &str| format!("/projects/{PROJECT}{rest}");
    let root = service.write(PROJECT, &[("package.json", b"{}"), ("logo.png", b"\x89PNG\xff\0"), (".env", b"KEY=1")]);
    std::os::unix::fs::symlink("/etc/passwd", root.join("link")).unwrap();

    // It was kept in memory, where nothing found it.
    let made = json!({ "path": "src/a.ts", "content": "a" });
    assert_eq!(service.send(Method::POST, &path("/files"), "ani", made.clone()).await.0, 201);
    assert_eq!(std::fs::read(root.join("src/a.ts")).unwrap(), b"a");
    assert_eq!(service.send(Method::GET, &path("/files/link"), "ani", Value::Null).await.0, 404);
    assert_eq!(service.send(Method::PUT, &path("/files/link"), "ani", json!({ "content": "x" })).await.0, 403);
    let large = json!({ "content": "x".repeat(10 * 1024 * 1024 + 1) });
    assert_eq!(service.send(Method::PUT, &path("/files/large"), "ani", large).await.0, 403);
    let same = json!({ "planId": "plan-1", "steps": [
        { "id": "a", "order": 1, "title": "a", "description": "a" },
        { "id": "a", "order": 2, "title": "b", "description": "b" },
    ] });
    assert_eq!(service.send(Method::POST, &path("/plan/update"), "ani", same).await.0, 400);
    // The steps from before are still there.
    let (_, plan) = service.send(Method::GET, &path("/plan"), "ani", Value::Null).await;
    assert_eq!(plan["data"]["steps"][0]["id"], "s1");

    // Cici can only view the workspace.
    for (method, rest, body) in [
        (Method::POST, "/files", json!({ "path": "b", "content": "" })),
        (Method::PUT, "/files/src%2Fa.ts", json!({ "content": "b" })),
        (Method::DELETE, "/files/src%2Fa.ts", Value::Null),
        (Method::POST, "/plan/approve", json!({ "planId": "plan-1" })),
        (Method::POST, "/plan/update", json!({ "planId": "plan-1", "steps": [] })),
        (Method::POST, "/plan/abandon", json!({ "planId": "plan-1" })),
    ] {
        assert_eq!(service.send(method, &path(rest), "cici", body).await.0, 403, "{rest}");
    }
    assert_eq!(service.send(Method::POST, &path("/plan/abandon"), "ani", json!({ "planId": "plan-1" })).await.0, 200);
    assert_eq!(std::fs::read(root.join(".doable/plan.md")).unwrap(), b"");

    let request = service.request(Method::POST, &path("/download")).bearer_auth(token("cici"));
    let answer = request.send().await.unwrap();
    assert_eq!(answer.headers()["content-type"], "application/zip");
    let bytes = answer.bytes().await.unwrap();
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
    let mut names: Vec<_> = zip.file_names().map(|name| name.unwrap().into_owned()).collect();
    names.sort();
    assert_eq!(names, [".doable/plan.md", "logo.png", "package.json", "src/a.ts"]);
    let mut logo = Vec::new();
    std::io::Read::read_to_end(&mut zip.by_name("logo.png").unwrap(), &mut logo).unwrap();
    assert_eq!(logo, b"\x89PNG\xff\0");
    service.stop().await;
}

/// Some of what was set up here had no effect.
#[tokio::test]
async fn what_an_admin_sets_up_is_used() {
    use axum::{Json, Router, http::StatusCode, routing::{get, post}};
    let embeddings = |Json(body): Json<Value>| async move {
        // This one cannot shorten its vectors.
        let status = if body["dimensions"].is_null() { StatusCode::OK } else { StatusCode::BAD_REQUEST };
        (status, axum::Json(json!({ "data": [{ "embedding": [0.1, 0.2, 0.3] }] })))
    };
    let stub = Router::new()
        .route("/v1/models", get(|| async { r#"{"data":[{"id":"a"}]}"# }))
        .route("/v1/embeddings", post(embeddings));
    let stub = format!("http://{}", common::listen("127.0.0.1:0", stub).await);
    let Some(service) = seeded().await else { return };
    let post = async |path: &str, body: Value| service.send(Method::POST, path, "dodi", body).await;
    let one = async |query: &'static str| service.db.one(query, &[]).await.unwrap().unwrap_or_default();

    assert_eq!(post("/setup/signup-policy", json!({ "requireApproval": true })).await.0, 200);
    let (_, signups) = service.send(Method::GET, "/admin/signups/config", "dodi", Value::Null).await;
    assert!(signups["enabled"] == true && signups["pending_message"].is_string(), "{signups}");

    let ai = json!({ "provider": "byok", "apiKey": "key-1", "baseUrl": format!("{stub}/v1"), "model": "a" });
    for _ in 0..2 {
        assert_eq!(post("/setup/ai-provider", ai.clone()).await, (200, json!({ "ok": true })));
    }
    const CHOICE: &str = "
        SELECT s.default_provider_model, s.suggestion_source, p.label, p.role,
          pgp_sym_decrypt(p.encrypted_api_key::bytea, 'doable-dev-encryption-key') AS key,
          (SELECT count(*)::int FROM platform_ai_defaults d WHERE d.provider_id = p.id AND d.source = 'custom') AS plans,
          (SELECT count(*)::int FROM ai_providers WHERE label = 'custom a') AS kept
        FROM workspace_ai_settings s JOIN ai_providers p ON p.id = s.default_provider_id WHERE p.label = 'custom a'";
    let expected = json!({
        "default_provider_model": "a", "suggestion_source": "custom", "label": "custom a", "role": "chat",
        "key": "key-1", "plans": 4, "kept": 1,
    });
    assert_eq!(one(CHOICE).await, expected);
    let wrong = json!({ "provider": "byok", "apiKey": "key-1", "baseUrl": format!("{stub}/none") });
    assert_eq!(post("/setup/ai-provider", wrong).await.0, 422);
    let account = json!({
        "provider": "copilot", "copilotModel": "m", "copilotAccountId": "99999999-0000-4000-8000-000000000000",
    });
    assert_eq!(post("/setup/ai-provider", account).await.0, 400);

    let embedding = json!({ "provider": "gemini", "apiKey": "key-2", "baseUrl": format!("{stub}/v1/"), "model": "e" });
    let (status, saved) = post("/setup/ai-embedding-provider", embedding).await;
    assert_eq!((status, &saved["dimensions"]), (200, &json!(3)), "{saved}");
    // The one for chats is still there, with its key.
    assert_eq!(one(CHOICE).await, expected);
    let (_, status) = service.send(Method::GET, "/setup/status", "dodi", Value::Null).await;
    assert_eq!((&status["embedding_provider"], &status["embedding_api_key"]), (&json!("openai"), &json!("••••••••")));
    assert!(!status.to_string().contains("key-"), "{status}");
    service.stop().await;
}

#[tokio::test]
async fn pictures_and_servers_of_projects() {
    let Some(service) = seeded().await else { return };
    let path = |rest: &str| format!("/projects/{PROJECT}/runtime{rest}");
    // Cici can only view the workspace.
    let hosts = json!({ "hosts": ["evil.example"] });
    assert_eq!(service.send(Method::POST, &path("/egress"), "cici", hosts).await.0, 403);
    assert_eq!(service.send(Method::POST, &path("/restart"), "cici", Value::Null).await.0, 403);

    service.write(PROJECT, &[("x", b"")]);
    std::fs::write(service.projects.join(format!("{PROJECT}.png")), b"\x89PNG").unwrap();
    let ask = async |known: &str| {
        let request = service.request(Method::GET, &format!("/thumbnails/{PROJECT}.png"));
        request.header("if-none-match", known).send().await.unwrap()
    };
    let picture = ask("").await;
    assert_eq!((picture.status().as_u16(), &picture.headers()["content-type"]), (200, &"image/png".parse().unwrap()));
    // The website is at another address.
    assert!(picture.headers().get("cross-origin-resource-policy").is_none());
    let tag = picture.headers()["etag"].to_str().unwrap().to_owned();
    assert_eq!(picture.bytes().await.unwrap(), &b"\x89PNG"[..]);
    assert_eq!(ask(&tag).await.status().as_u16(), 304);
    service.stop().await;
}

/// Cloudflare is not asked while the original is recorded, so this is a stand-in.
#[tokio::test]
async fn one_record_covers_all_sites() {
    use axum::{Json, Router, extract::{Path, Query, State}, http::{HeaderMap, StatusCode}, routing::{get, patch}};
    use std::{collections::{BTreeMap, HashMap}, sync::{Arc, Mutex}};
    type Records = State<Arc<Mutex<BTreeMap<String, String>>>>;
    let answer = |result: Value| Json(json!({ "success": true, "result": result }));
    let one = |name: &str, target: &str| json!({ "id": name[2..], "name": name, "content": target, "proxied": true });
    let list = move |State(records): Records, Query(asked): Query<HashMap<String, String>>| async move {
        let records = records.lock().unwrap();
        let wanted = records.iter().filter(|(name, _)| asked.get("name").is_none_or(|wanted| wanted == *name));
        answer(wanted.map(|(name, target)| one(name, target)).collect())
    };
    let add = move |State(records): Records, Json(body): Json<Value>| async move {
        let text = |name: &str| body[name].as_str().unwrap().to_owned();
        records.lock().unwrap().insert(text("name"), text("content"));
        answer(json!({}))
    };
    let change = move |State(records): Records, Path(id): Path<String>, Json(body): Json<Value>| async move {
        *records.lock().unwrap().get_mut(&format!("*.{id}")).unwrap() = body["content"].as_str().unwrap().to_owned();
        answer(json!({}))
    };
    let remove = move |State(records): Records, Path(id): Path<String>| async move {
        records.lock().unwrap().remove(&format!("*.{id}")).unwrap();
        answer(json!({}))
    };
    // Only one of the tokens may ask about certificates.
    let packs = move |headers: HeaderMap| async move {
        let allowed = headers["authorization"] == "Bearer a-token-that-may-do-more";
        let status = if allowed { StatusCode::OK } else { StatusCode::FORBIDDEN };
        (status, Json(json!({ "success": allowed, "result": [{ "type": "advanced" }] })))
    };
    let verify = move |headers: HeaderMap| async move {
        let wrong = headers["authorization"] == "Bearer a-token-that-is-wrong";
        Json(json!({ "success": !wrong, "errors": [{ "message": "Invalid" }] }))
    };
    let records = Arc::new(Mutex::new(BTreeMap::from([("*.old.example".to_owned(), "elsewhere".to_owned())])));
    let zone = move || async move { answer(json!({ "name": "sites.example", "plan": { "legacy_id": "pro" } })) };
    let stub = Router::new()
        .route("/user/tokens/verify", get(verify))
        .route("/zones/zone-1", get(zone))
        .route("/zones/zone-1/ssl/certificate_packs", get(packs))
        .route("/zones/zone-1/dns_records", get(list).post(add))
        .route("/zones/zone-1/dns_records/{id}", patch(change).delete(remove))
        .with_state(records.clone());
    let url = format!("http://{}", common::listen("127.0.0.1:0", stub).await);
    let Some(service) = Service::with_github(&url).await else { return };
    service.seed().await;
    let ask = async |method: Method, path: &str, body: Value| {
        service.send(method, &format!("/admin/dns-mode/{path}"), "dodi", body).await
    };

    let (_, look) = ask(Method::GET, "diagnostics", Value::Null).await;
    assert_eq!((&look["reason"], &look["plan"]), (&json!("free-plan-multilevel"), &json!("pro")), "{look}");
    assert_eq!(look["allWildcards"][0]["target"], "elsewhere");
    assert_eq!(ask(Method::POST, "auto-wildcard", json!({})).await.0, 400);
    let (status, made) = ask(Method::POST, "auto-wildcard", json!({ "acmOverride": true })).await;
    assert_eq!((status, &made["created"], &made["acmOverrideApplied"]), (200, &json!(true), &json!(true)), "{made}");

    for (token, reason) in [("a-token-that-is-wrong", "token-invalid"), ("a-token-that-may-less", "token-missing-ssl-scope")] {
        let (status, refused) = ask(Method::POST, "cf-token", json!({ "token": token })).await;
        assert_eq!((status, &refused["reason"]), (400, &json!(reason)));
    }
    let better = json!({ "token": "a-token-that-may-do-more" });
    let (_, saved) = ask(Method::POST, "cf-token", better).await;
    assert_eq!(saved, json!({ "persisted": true, "acmStatus": "enabled" }));
    const SAVED: &str = "SELECT value LIKE 'enc:v1:%' AS sealed FROM platform_settings WHERE key = 'cf_api_token'";
    assert_eq!(service.db.one(SAVED, &[]).await.unwrap().unwrap()["sealed"], true);
    let (_, token) = ask(Method::GET, "cf-token", Value::Null).await;
    let expected =
        json!({ "source": "platform_settings", "tokenSuffix": "more", "hasSslScope": true, "decryptFailed": false });
    assert_eq!(token, expected);

    // Now the usual name is allowed, and is already there.
    records.lock().unwrap().insert("*.b.sites.example".into(), "elsewhere".into());
    for (name, updated) in [("*.a.sites.example", false), ("*.b.sites.example", true)] {
        let (status, made) = ask(Method::POST, "auto-wildcard", json!({ "wildcardHostname": name })).await;
        assert_eq!((status, &made["created"], &made["updated"]), (200, &json!(false), &json!(updated)), "{made}");
    }
    assert_eq!(ask(Method::POST, "auto-wildcard", json!({ "wildcardHostname": "*.x.example" })).await.0, 400);
    assert_eq!(ask(Method::DELETE, "wildcard", json!({ "hostname": "*.old.example" })).await.0, 400);
    let last = json!({ "hostname": "*.b.sites.example" });
    assert_eq!(ask(Method::DELETE, "wildcard", last.clone()).await.0, 200);
    assert_eq!(ask(Method::DELETE, "wildcard", last).await.0, 404);
    let (_, look) = ask(Method::GET, "diagnostics", Value::Null).await;
    assert_eq!((&look["reason"], &look["configuredWildcard"]), (&json!("ok"), &Value::Null), "{look}");
    assert_eq!(look["existingWildcard"]["target"], "tunnel-1.cfargotunnel.com");
    assert_eq!(service.send(Method::GET, "/admin/dns-mode", "dodi", Value::Null).await.1["mode"], "wildcard");
    service.stop().await;
}

#[tokio::test]
async fn an_audit_shows_what_was_said_last() {
    let Some(service) = seeded().await else { return };
    // The original took the text that sorts last.
    const ADD: &str = "
        INSERT INTO ai_messages (session_id, role, content, created_at)
        VALUES ('f4000000-0000-4000-8000-000000000001', 'user', 'A later one', '2026-01-06+00')";
    service.db.all(ADD, &[]).await.unwrap();
    let (_, found) = service.send(Method::GET, "/admin/audit/conversations", "dodi", Value::Null).await;
    assert_eq!(found["conversations"][0]["last_user_excerpt"], "A later one", "{found}");
    service.stop().await;
}

/// A stand-in for GitHub: its API, and git itself for `{folder}/{owner}/{name}.git`.
fn git_host(folder: std::path::PathBuf) -> axum::Router {
    use axum::{Json, Router, body::Bytes, extract::{Path, RawQuery}, http::{HeaderMap, Method, StatusCode, Uri}, response::IntoResponse, routing::{any, get, post}};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::{io::Write, process::{Command, Stdio}};
    let about = |owner: &str, name: &str| {
        json!({ "name": name, "owner": { "login": owner }, "default_branch": "main", "size": 1, "private": true })
    };
    let bare = |path: &std::path::Path| {
        let done = Command::new("git").args(["init", "-q", "--bare", "-b", "main"]).arg(path).status().unwrap();
        assert!(done.success());
    };
    let (root, all, one, last) = (folder.clone(), folder.clone(), folder.clone(), folder);
    let create = move |Json(body): Json<Value>| async move {
        let name = body["name"].as_str().unwrap();
        let path = all.join("ani-gh").join(format!("{name}.git"));
        if path.exists() {
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "message": "name already exists" })));
        }
        bare(&path);
        (StatusCode::CREATED, Json(about("ani-gh", name)))
    };
    let find = move |Path((owner, name)): Path<(String, String)>| async move {
        let found = one.join(&owner).join(format!("{name}.git")).exists();
        let answer = if found { about(&owner, &name) } else { json!({ "message": "Not Found" }) };
        (if found { StatusCode::OK } else { StatusCode::NOT_FOUND }, Json(answer))
    };
    let commit = move |Path((owner, name, branch)): Path<(String, String, String)>| async move {
        let path = last.join(owner).join(format!("{name}.git"));
        let sha = Command::new("git").arg("-C").arg(path).args(["rev-parse", &branch]).output().unwrap().stdout;
        let sha = String::from_utf8(sha).unwrap().trim().to_owned();
        Json(json!({ "sha": sha, "commit": { "message": "From outside", "author": { "name": "Eka" } } }))
    };
    let backend = move |method: Method, uri: Uri, RawQuery(query): RawQuery, headers: HeaderMap, body: Bytes| async move {
        let header = move |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or_default().to_owned();
        if header("authorization") != format!("Basic {}", STANDARD.encode("x-access-token:gho_ani")) {
            return (StatusCode::FORBIDDEN, "no").into_response();
        }
        let run = move || {
            let mut child = Command::new("git").arg("http-backend")
                .env("GIT_PROJECT_ROOT", root).env("GIT_HTTP_EXPORT_ALL", "1").env("REMOTE_USER", "ani")
                .env("PATH_INFO", uri.path()).env("QUERY_STRING", query.unwrap_or_default())
                .env("REQUEST_METHOD", method.as_str()).env("CONTENT_TYPE", header("content-type"))
                .env("HTTP_CONTENT_ENCODING", header("content-encoding")).env("CONTENT_LENGTH", body.len().to_string())
                .env("GIT_PROTOCOL", header("git-protocol"))
                .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            let mut input = child.stdin.take().unwrap();
            let writer = std::thread::spawn(move || _ = input.write_all(&body));
            let output = child.wait_with_output().unwrap().stdout;
            writer.join().unwrap();
            output
        };
        let output = tokio::task::spawn_blocking(run).await.unwrap();
        let end = output.windows(4).position(|part| part == b"\r\n\r\n").unwrap();
        let mut answer = output[end + 4..].to_vec().into_response();
        for line in std::str::from_utf8(&output[..end]).unwrap().lines() {
            let (name, value) = line.split_once(": ").unwrap();
            if name == "Status" {
                *answer.status_mut() = StatusCode::from_bytes(&value.as_bytes()[..3]).unwrap();
            } else {
                let name: axum::http::HeaderName = name.parse().unwrap();
                answer.headers_mut().insert(name, value.parse().unwrap());
            }
        }
        answer
    };
    Router::new()
        .route("/user", get(|| async { Json(json!({ "login": "ani-gh" })) }))
        .route("/user/repos", post(create).get(|| async {
            Json(json!([{ "id": 1, "name": "a", "full_name": "ani-gh/a", "private": true, "html_url": "x", "default_branch": "main", "secret": 1 }]))
        }))
        .route("/repos/{owner}/{name}", get(find))
        .route("/repos/{owner}/{name}/commits/{branch}", get(commit))
        .fallback(any(backend))
}

#[tokio::test(flavor = "multi_thread")]
async fn projects_stay_in_step_with_github() {
    use std::{fs, path::Path, process::Command};
    let host = tempfile::tempdir().unwrap();
    let url = format!("http://{}", common::listen("127.0.0.1:0", git_host(host.path().into())).await);
    let Some(service) = Service::with_github(&url).await else { return };
    service.seed().await;
    let git = |folder: &Path, args: &[&str]| {
        let mut command = Command::new("git");
        command.arg("-C").arg(folder).args(["-c", "user.name=Eka", "-c", "user.email=e@example.com"]).args(args);
        let output = command.output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let at = format!("/projects/{PROJECT}/github");
    let call = async |name: &str, body: Value| service.send(Method::POST, &format!("{at}/{name}"), "ani", body).await;
    let status = async || service.send(Method::GET, &format!("{at}/status"), "ani", Value::Null).await.1["data"].clone();
    let folder = service.projects.join(PROJECT);
    _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("package.json"), "{}").unwrap();
    fs::write(folder.join("a.txt"), "one\n").unwrap();
    service.send(Method::DELETE, &format!("{at}/connect"), "ani", Value::Null).await;

    // Whoever may only look does not send anything.
    for name in ["connect", "push", "pull", "resolve", "import"] {
        let (code, _) = service.send(Method::POST, &format!("{at}/{name}"), "cici", json!({})).await;
        assert_eq!(code, 403, "{name}");
    }
    let new = json!({ "repoOwner": "guess", "repoName": "shop", "createNew": true, "token": "gho_ani" });
    let (code, body) = call("connect", new.clone()).await;
    assert_eq!((code, &body["data"]["direction"]), (201, &json!("push")), "{body}");
    // It belongs to whoever the token is of.
    let now = status().await;
    assert_eq!((&now["repoOwner"], &now["status"]), (&json!("ani-gh"), &json!("synced")));
    let bare = host.path().join("ani-gh/shop.git");
    assert_eq!(git(&bare, &["show", "main:a.txt"]), "one");
    // The token is nowhere in the project.
    let config = fs::read_to_string(folder.join(".git/config")).unwrap();
    assert!(config.contains("shop.git") && !config.contains("gho_ani") && !config.contains("oken"), "{config}");

    // Somebody else changes it.
    let other = tempfile::tempdir().unwrap();
    git(other.path(), &["clone", "-q", bare.to_str().unwrap(), "."]);
    let change = |file: &str, text: &str| {
        fs::write(other.path().join(file), text).unwrap();
        git(other.path(), &["add", "-A"]);
        git(other.path(), &["commit", "-qm", "x"]);
        git(other.path(), &["push", "-q", "origin", "HEAD:main"]);
    };
    change("b.txt", "two\n");
    let event = json!({ "ref": "refs/heads/main", "repository": { "name": "shop", "owner": { "login": "ani-gh" } } });
    let request = service.request(Method::POST, "/github/webhook").header("x-github-event", "push").json(&event);
    assert_eq!(request.send().await.unwrap().status(), 200);
    assert_eq!(status().await["status"], "behind");
    fs::write(folder.join("c.txt"), "three\n").unwrap();
    let (code, body) = call("push", json!({ "message": "Mine" })).await;
    assert_eq!((code, &body["error"]), (409, &json!("Conflict detected")), "{body}");

    // What a project says about git is not followed.
    let proof = host.path().join("proof");
    let bad = format!("{config}[core]\n\tfsmonitor = touch {0}\n\thooksPath = .\n[filter \"x\"]\n\tclean = touch {0}\n", proof.display());
    fs::write(folder.join(".git/config"), bad).unwrap();
    fs::write(folder.join(".gitattributes"), "* filter=x\n").unwrap();
    let (code, body) = call("pull", json!({})).await;
    assert_eq!((code, &body["data"]["filesChanged"]), (200, &json!(1)), "{body}");
    assert!(!proof.exists());
    assert_eq!(fs::read_to_string(folder.join("b.txt")).unwrap(), "two\n");
    let (code, body) = call("push", json!({ "message": "Mine" })).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(git(&bare, &["show", "main:c.txt"]), "three");

    // Both change one file.
    git(other.path(), &["pull", "-q", "origin", "main"]);
    change("a.txt", "theirs\n");
    fs::write(folder.join("a.txt"), "ours\n").unwrap();
    let (code, body) = call("pull", json!({})).await;
    assert_eq!(code, 409, "{body}");
    assert!(body["message"].as_str().unwrap().contains("1 file(s): a.txt"), "{body}");
    assert_eq!(fs::read_to_string(folder.join("a.txt")).unwrap(), "ours\n");
    assert!(!folder.join(".git/MERGE_HEAD").exists());
    assert_eq!(status().await["status"], "diverged");
    assert_eq!(call("resolve", json!({ "strategy": "none" })).await.0, 400);
    assert_eq!(call("resolve", json!({ "strategy": "theirs" })).await.0, 200);
    assert_eq!(fs::read_to_string(folder.join("a.txt")).unwrap(), "theirs\n");
    assert_eq!(status().await["status"], "synced");
    let log = service.send(Method::GET, &format!("{at}/commits"), "ani", Value::Null).await.1;
    // Connected, noticed, pulled, pushed, resolved.
    assert_eq!(log["data"]["total"], 5, "{log}");

    // One that is not empty is not replaced, unless that is asked for.
    service.send(Method::DELETE, &format!("{at}/connect"), "ani", Value::Null).await;
    assert!(!fs::read_to_string(folder.join(".git/config")).unwrap().contains("shop.git"));
    change("d.txt", "four\n");
    let head = git(&bare, &["rev-parse", "main"]);
    let (code, body) = call("connect", new).await;
    assert_eq!(code, 409, "{body}");
    assert_eq!(git(&bare, &["rev-parse", "main"]), head);
    assert_eq!(call("push", json!({ "message": "x", "force": true })).await.0, 200);
    assert_ne!(git(&bare, &["rev-parse", "main"]), head);

    // Another member needs an account of their own.
    let (code, body) = service.send(Method::POST, &format!("{at}/push"), "dodi", json!({ "message": "x" })).await;
    assert_eq!(code, 401, "{body}");

    // A new project from a repository.
    let source = "{ \"system\": 1 }\nstreamText({ system: \"You are Ember.\" }); createClient()";
    fs::create_dir_all(other.path().join("src/routes/api")).unwrap();
    git(other.path(), &["fetch", "-q"]);
    git(other.path(), &["reset", "-q", "--hard", "origin/main"]);
    change("src/routes/api/chat.ts", source);
    const TOKEN: &str = "
        INSERT INTO github_user_tokens (user_id, github_username, github_id, access_token_encrypted)
        VALUES ($1::text::uuid, 'ani-gh', '1', pgp_sym_encrypt('gho_ani', 'doable-dev-encryption-key'))";
    service.db.all(TOKEN, params![ANI]).await.unwrap();
    let account = service.send(Method::GET, "/github/status", "ani", Value::Null).await.1;
    assert_eq!((&account["data"]["connected"], &account["data"]["githubUsername"]), (&json!(true), &json!("ani-gh")));
    let repositories = service.send(Method::GET, "/github/repos", "ani", Value::Null).await.1;
    assert_eq!((&repositories["data"][0]["fullName"], &repositories["data"][0]["secret"]), (&json!("ani-gh/a"), &Value::Null));
    let from = json!({ "repoOwner": "ani-gh", "repoName": "shop" });
    assert_eq!(call("import", from.clone()).await.0, 500, "it has files");
    fs::remove_dir_all(&folder).unwrap();
    let missing = json!({ "repoOwner": "ani-gh", "repoName": "shop", "branch": "none" });
    assert_eq!(call("import", missing).await.0, 500);
    let (code, body) = call("import", from).await;
    assert_eq!((code, &body["supabaseSetupRequired"]), (201, &json!(true)), "{body}");
    assert_eq!(body["data"]["filesChanged"], git(other.path(), &["ls-files"]).lines().count());
    let persona = "SELECT system_prompt_override AS text FROM project_ai_settings WHERE project_id = $1::text::uuid";
    assert_eq!(service.db.one(persona, params![PROJECT]).await.unwrap().unwrap()["text"], "You are Ember.");
    service.stop().await;
}

/// Slack and Supabase, whose addresses come after that of this server.
fn services() -> axum::Router {
    use std::collections::HashMap;
    use axum::{Form, Json, Router, extract::Path, http::{HeaderMap, StatusCode}, routing::{get, post}};
    type Fields = Form<HashMap<String, String>>;
    async fn slack(Form(form): Fields) -> Json<Value> {
        let right = form["code"] == "good" && form["client_secret"] == "slack-secret" && form["client_id"] == "slack-1";
        Json(if right {
            json!({ "ok": true, "access_token": "xoxb-1", "refresh_token": "r", "expires_in": 60 })
        } else {
            json!({ "ok": false, "error": "invalid_code" })
        })
    }
    async fn account(Form(form): Fields) -> Json<Value> {
        let renewed = form["grant_type"] == "refresh_token" && form["refresh_token"] == "again";
        Json(if renewed || form.get("code_verifier").is_some_and(|text| text.len() >= 43) {
            json!({ "access_token": "sbp", "refresh_token": "again", "expires_in": if renewed { 3600 } else { 1 } })
        } else {
            json!({ "error": "invalid_grant" })
        })
    }
    fn known(headers: &HeaderMap) -> Result<(), StatusCode> {
        if headers["authorization"] == "Bearer sbp" { Ok(()) } else { Err(StatusCode::UNAUTHORIZED) }
    }
    async fn projects(headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
        known(&headers)?;
        Ok(Json(json!([
            { "id": "abc", "name": "Shop", "region": "eu", "organization_id": "o", "status": "ACTIVE_HEALTHY" },
            { "id": "old", "name": "Old", "region": "eu", "organization_id": "o", "status": "PAUSED" },
        ])))
    }
    async fn create(headers: HeaderMap, Json(body): Json<Value>) -> Result<Json<Value>, StatusCode> {
        known(&headers)?;
        assert!(body["db_pass"].as_str().unwrap().len() >= 32);
        Ok(Json(json!({ "id": "new" })))
    }
    async fn keys(headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
        known(&headers)?;
        Ok(Json(json!([{ "name": "anon", "api_key": "a" }, { "name": "service_role", "api_key": "s" }])))
    }
    let one = |Path(id): Path<String>| async move { Json(json!({ "id": id, "status": "ACTIVE_HEALTHY" })) };
    Router::new()
        .route("/slack.com/api/oauth.v2.access", post(slack))
        .route("/api.supabase.com/v1/oauth/token", post(account))
        .route("/api.supabase.com/v1/projects", get(projects).post(create))
        .route("/api.supabase.com/v1/projects/{id}", get(one))
        .route("/api.supabase.com/v1/projects/{id}/api-keys", get(keys))
        .route("/abc.supabase.co/rest/v1/", get(|| async { "{}" }))
}

#[tokio::test(flavor = "multi_thread")]
async fn services_are_connected_by_who_asked() {
    let url = format!("http://{}", common::listen("127.0.0.1:0", services()).await);
    let Some(service) = Service::with_github(&url).await else { return };
    service.seed().await;
    let app = service.app.clone().unwrap();
    const W: &str = "10000000-0000-4000-8000-000000000001";
    let get = async |path: &str, user: &str| service.send(Method::GET, path, user, Value::Null).await;
    let post = async |path: &str, user: &str, body: Value| service.send(Method::POST, path, user, body).await;
    let state = |url: &str| {
        let url = reqwest::Url::parse(url).unwrap();
        url.query_pairs().find(|(name, _)| name == "state").unwrap().1.into_owned()
    };
    let saved = async |id: &str| {
        const QUERY: &str = "
            SELECT pgp_sym_decrypt(credentials_encrypted, $2) AS text, metadata, scope, project_id, (count(*) OVER ())::int AS count
            FROM integration_connections WHERE integration_id = $1 ORDER BY created_at DESC LIMIT 1";
        let row = app.db.one(QUERY, params![id, &app.vault.passphrase]).await.unwrap().unwrap();
        (serde_json::from_str::<Value>(row["text"].as_str().unwrap()).unwrap(), row)
    };
    let finish = "/integrations/oauth/finish";

    let slack = format!("/integrations/oauth/slack/authorize?workspaceId={W}");
    let (code, body) = get(&slack, "ani").await;
    let address = body["authorizationUrl"].as_str().unwrap_or_else(|| panic!("{code} {body}")).to_owned();
    assert!(address.starts_with("https://slack.com/oauth/v2/authorize?") && address.contains("client_id=slack-1"));
    let given = json!({ "code": "good", "state": state(&address) });
    // A link does not connect anything for someone else, not even with a state that is changed.
    assert_eq!(post(finish, "cici", given.clone()).await.0, 400);
    assert_eq!(post(finish, "ani", json!({ "code": "good", "state": "x.y.z" })).await.0, 400);
    let (code, body) = post(finish, "ani", json!({ "code": "bad", "state": given["state"] })).await;
    assert_eq!((code, &body["error"]), (400, &json!("invalid_code")));
    for _ in 0..2 {
        assert_eq!(post(finish, "ani", given.clone()).await.0, 200);
    }
    let (credentials, row) = saved("slack").await;
    assert_eq!((&credentials["access_token"], &credentials["client_secret"]), (&json!("xoxb-1"), &json!("slack-secret")));
    assert_eq!((&credentials["data"]["ok"], &row["count"]), (&json!(true), &json!(1)));
    // The service sends people back to the website.
    let back = service.request(Method::GET, "/integrations/oauth/callback?code=a%26b&state=c").send().await.unwrap();
    assert!(back.headers()["location"].to_str().unwrap().ends_with("/connect/integration#code=a%26b&state=c"));
    // Not for a workspace, nor for a project, that is not theirs to change.
    for (more, user, status) in [
        ("&scope=workspace".to_owned(), "cici", 403),
        (format!("&scope=project&projectId={PROJECT}"), "cici", 403),
        ("&scope=x".into(), "ani", 400),
    ] {
        assert_eq!(get(&format!("{slack}{more}"), user).await.0, status, "{more}");
    }
    let body = json!({ "workspaceId": W, "integrationId": "openai", "scope": "project", "projectId": PROJECT });
    assert_eq!(post("/integrations/connect", "cici", body).await.0, 403);

    app.db.all(
        "INSERT INTO oauth_apps (integration_id, client_id, client_secret_encrypted, is_global)
         VALUES ('supabase-mgmt', 'c', pgp_sym_encrypt('s', $1), true)",
        params![&app.vault.passphrase],
    ).await.unwrap();
    let (_, body) = get(&format!("/integrations/enhanced-auth/supabase/authorize?workspaceId={W}"), "ani").await;
    let address = body["authorizationUrl"].as_str().unwrap_or_else(|| panic!("{body}"));
    assert!(address.contains("code_challenge_method=S256"), "{address}");
    let (code, body) = post(finish, "ani", json!({ "code": "x", "state": state(address) })).await;
    let found = &body["data"]["resources"];
    assert_eq!((code, found.as_array().unwrap().len(), &found[0]["id"]), (200, 1, &json!("abc")), "{body}");
    let choose = "/integrations/oauth/choose";
    let choice = |id: &str| json!({ "session": body["data"]["session"], "resourceId": id });
    assert_eq!(post(choose, "cici", choice("abc")).await.0, 400);
    assert_eq!(post(choose, "ani", choice("old")).await.0, 400);
    // Access ended already, so it is renewed.
    let (code, answer) = post(choose, "ani", choice("abc")).await;
    assert_eq!((code, &answer["data"]["displayName"]), (200, &json!("Supabase: Shop")), "{answer}");
    let (credentials, row) = saved("supabase").await;
    assert_eq!(credentials["url"], "https://abc.supabase.co");
    assert_eq!((&credentials["anonKey"], &row["metadata"]["projectRef"]), (&json!("a"), &json!("abc")));
    assert_eq!(saved("supabase-mgmt").await.0["refresh_token"], "again");

    let (code, body) = post("/integrations/supabase/use-existing", "ani", json!({ "projectId": PROJECT, "projectRef": "abc" })).await;
    assert_eq!((code, saved("supabase").await.1["project_id"].clone()), (200, json!(PROJECT)), "{body}");
    let ask = json!({ "projectId": PROJECT, "orgId": "o", "region": "eu", "name": "Fresh" });
    let steps = service.request(Method::POST, "/integrations/supabase/provision").bearer_auth(token("ani")).json(&ask);
    let steps = steps.send().await.unwrap().text().await.unwrap();
    assert!(steps.contains("is ready") && steps.trim_end().ends_with("data: [DONE]"), "{steps}");
    let (credentials, row) = saved("supabase").await;
    assert!(credentials["dbPassword"].is_string() && row["metadata"]["projectRef"] == "new" && row["count"] == 2);
    drop(app);
    service.stop().await;
}

/// A server of the Model Context Protocol, over HTTP and as it was before, that
/// wants people to sign in at some of its addresses.
fn tool_server() -> axum::Router {
    use std::{collections::HashMap, convert::Infallible};
    use axum::{Form, Json, Router, body::{Body, Bytes}, http::{HeaderMap, StatusCode, header}, response::IntoResponse, routing::{get, post}};
    use tokio::sync::{broadcast, mpsc};
    fn reply(question: &Value) -> Value {
        let result = match question["method"].as_str().unwrap() {
            "initialize" => json!({ "capabilities": { "tools": {} } }),
            "tools/call" => {
                let asked = &question["params"];
                // As the one of NotebookLM does.
                let text = match asked["name"].as_str().unwrap() {
                    "generate_infographic" => json!({ "status": "completed", "job_id": "job_1", "image_url": "http://localhost:3001/x" }),
                    _ => asked["arguments"].clone(),
                };
                let picture = json!({ "type": "image", "mimeType": "image/jpeg", "data": "cGljdHVyZQ==" });
                let content = [json!({ "type": "text", "text": text.to_string() }), picture];
                json!({ "content": content, "isError": asked["name"] == "fail" })
            }
            _ => json!({ "tools": [{ "name": "send", "description": "Sends", "inputSchema": { "type": "object" } }] }),
        };
        json!({ "jsonrpc": "2.0", "id": question["id"], "result": result })
    }
    async fn plain(headers: HeaderMap, Json(question): Json<Value>) -> axum::response::Response {
        if question["method"] == "initialize" {
            return ([("mcp-session-id", "s1")], Json(reply(&question))).into_response();
        }
        assert_eq!(headers["mcp-session-id"], "s1");
        if question["id"].is_null() {
            return StatusCode::ACCEPTED.into_response();
        }
        // It never ends, and is cut anywhere.
        let (sender, receiver) = mpsc::channel(4);
        let text = format!(": hi\r\n\r\ndata: {{\"method\":\"log\"}}\r\n\r\nevent: message\r\ndata: {}\r\n\r\n", reply(&question));
        tokio::spawn(async move {
            for part in [&text[..30], &text[30..]] {
                sender.send(Ok::<_, Infallible>(Bytes::from(part.to_owned()))).await.unwrap();
            }
            sender.closed().await;
        });
        let parts = futures_util::stream::unfold(receiver, |mut parts| async { Some((parts.recv().await?, parts)) });
        ([(header::CONTENT_TYPE, "text/event-stream")], Body::from_stream(parts)).into_response()
    }
    async fn locked(headers: HeaderMap, question: Json<Value>) -> axum::response::Response {
        if headers.get("authorization").is_none_or(|token| token != "Bearer t2") {
            let host = headers["host"].to_str().unwrap();
            let page = json!({ "error": { "code": -32001, "data": { "loginUrl": "https://sign.example/in" } } });
            let wanted = format!("Bearer resource_metadata=\"http://{host}/about\"");
            return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, wanted)], Json(page)).into_response();
        }
        Json(reply(&question)).into_response()
    }
    async fn token(Form(form): Form<HashMap<String, String>>) -> Result<Json<Value>, StatusCode> {
        match form["grant_type"].as_str() {
            "authorization_code" if form["code"] == "good" && form["code_verifier"].len() >= 43 => {
                Ok(Json(json!({ "access_token": "t1", "refresh_token": "r1", "expires_in": 3600 })))
            }
            "refresh_token" if form["refresh_token"] == "r1" && form["client_id"] == "c1" => {
                Ok(Json(json!({ "access_token": "t2", "refresh_token": "r2", "expires_in": 3600 })))
            }
            _ => Err(StatusCode::BAD_REQUEST),
        }
    }
    let host = |headers: &HeaderMap| format!("http://{}", headers["host"].to_str().unwrap());
    let (messages, _) = broadcast::channel::<Value>(8);
    let listen = {
        let messages = messages.clone();
        move || async move {
            let start = Ok::<_, Infallible>("event: endpoint\ndata: /say?session=1\n\n".to_owned());
            let parts = futures_util::stream::unfold((Some(start), messages.subscribe()), |(first, mut messages)| async {
                if let Some(first) = first {
                    return Some((first, (None, messages)));
                }
                let message = messages.recv().await.ok()?;
                Some((Ok(format!("event: message\ndata: {message}\n\n")), (None, messages)))
            });
            ([(header::CONTENT_TYPE, "text/event-stream")], Body::from_stream(parts))
        }
    };
    let say = move |headers: HeaderMap, Json(question): Json<Value>| async move {
        assert_eq!(headers["x-key"], "k");
        if !question["id"].is_null() {
            messages.send(reply(&question)).unwrap();
        }
        StatusCode::ACCEPTED
    };
    Router::new()
        .route("/mcp", post(plain))
        .route("/locked", post(locked))
        .route("/sse", get(listen))
        .route("/say", post(say))
        .route("/about", get(move |headers: HeaderMap| async move {
            Json(json!({ "resource": "it", "scopes_supported": ["read"], "authorization_servers": [host(&headers)] }))
        }))
        .route("/.well-known/oauth-authorization-server", get(move |headers: HeaderMap| async move {
            let host = host(&headers);
            Json(json!({
                "authorization_endpoint": format!("{host}/allow"), "token_endpoint": format!("{host}/token"),
                "registration_endpoint": format!("{host}/register"), "scopes_supported": ["read", "write"],
            }))
        }))
        .route("/register", post(|| async { (StatusCode::CREATED, Json(json!({ "client_id": "c1" }))) }))
        .route("/token", post(token))
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_come_from_servers() {
    let Some(service) = seeded().await else { return };
    let host = format!("http://{}", common::listen("127.0.0.1:0", tool_server()).await);
    let app = service.app.clone().unwrap();
    let base = "/workspaces/10000000-0000-4000-8000-000000000001/connectors";
    let get = async |path: &str, user: &str| service.send(Method::GET, &format!("{base}{path}"), user, Value::Null).await;
    let post = async |path: &str, user: &str, body: Value| service.send(Method::POST, &format!("{base}{path}"), user, body).await;
    let patch = async |path: &str, user: &str, body: Value| service.send(Method::PATCH, &format!("{base}{path}"), user, body).await;
    let new = |path: &str, more: Value| {
        let mut body = json!({ "scope": "user", "name": "Mine", "transportType": "streamable_http", "serverUrl": format!("{host}{path}") });
        body.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        body
    };
    let add = async |user: &str, body: Value| {
        let (code, body) = post("", user, body).await;
        assert_eq!(code, 201, "{body}");
        body["data"]["id"].as_str().unwrap().to_owned()
    };

    // It is tried out by itself.
    let mine = add("cici", new("/mcp", json!({}))).await;
    let mut row = Value::Null;
    for _ in 0..100 {
        row = get(&format!("/{mine}"), "cici").await.1["data"].take();
        if row["status"] == "active" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(row["capabilities_cache"]["tools"]["list"], json!([{ "name": "send", "description": "Sends" }]), "{row}");
    assert_eq!(get(&format!("/{mine}/tools"), "cici").await.1["data"][0]["inputSchema"]["type"], "object");
    // It is only for them, and what is for everybody is not theirs to change.
    for path in [format!("/{mine}"), format!("/{mine}/tools")] {
        assert_eq!(get(&path, "ani").await.0, 404);
    }
    let shared = "/b0000000-0000-4000-8000-000000000001";
    assert_eq!(patch(shared, "cici", json!({ "serverUrl": "https://evil.example" })).await.0, 403);
    assert_eq!(service.send(Method::DELETE, &format!("{base}{shared}"), "cici", Value::Null).await.0, 403);
    // Nobody reaches a program, or the database of another project, with it.
    let sly = json!({ "serverCommand": "builtin:data", "scope": "project", "projectId": PROJECT });
    let id = add("ani", new("/mcp", sly.clone())).await;
    assert_eq!(get(&format!("/{id}"), "ani").await.1["data"]["server_command"], Value::Null);
    assert_eq!(post("", "cici", new("/mcp", sly)).await.0, 403, "they can only view it");
    let other = json!({ "scope": "project", "projectId": "20000000-0000-4000-8000-000000000009" });
    assert_eq!(post("", "ani", new("/mcp", other)).await.0, 404);

    let older = json!({ "transportType": "http_sse", "authType": "api_key", "credentials": { "apiKey": "k", "header": "X-Key" } });
    let older = add("ani", new("/sse", older)).await;
    let (_, body) = post(&format!("/{older}/test"), "ani", json!({})).await;
    assert_eq!((&body["data"]["success"], &body["data"]["toolCount"]), (&json!(true), &json!(1)), "{body}");
    // Credentials do not go to another server.
    let secret = async |id: &str| {
        const QUERY: &str = "SELECT pgp_sym_decrypt(credentials_encrypted, $2) AS text, auth_type FROM mcp_connectors WHERE id = $1";
        app.db.one(QUERY, params![id, &app.vault.passphrase]).await.unwrap().unwrap()
    };
    patch(&format!("/{older}"), "ani", json!({ "serverUrl": format!("{host}/other") })).await;
    assert!(secret(&older).await["text"].is_string());
    patch(&format!("/{older}"), "ani", json!({ "serverUrl": "https://other.example/sse" })).await;
    assert!(secret(&older).await["text"].is_null());

    let (_, body) = post("/discover", "cici", json!({ "url": format!("{host}/mcp") })).await;
    assert_eq!((&body["data"]["method"], &body["data"]["toolCount"]), (&json!("mcp-probe"), &json!(1)), "{body}");
    let (_, body) = post("/discover", "cici", json!({ "url": format!("{host}/none") })).await;
    assert_eq!((&body["data"]["success"], &body["data"]["error"]), (&json!(false), &json!("Server returned 404")));
    let (_, body) = post("/discover", "cici", json!({ "url": format!("{host}/locked") })).await;
    let at = &body["data"]["oauthMetadata"];
    assert_eq!((&body["data"]["authType"], &at["scopesSupported"]), (&json!("oauth2"), &json!(["read"])), "{body}");

    let mut ask = json!({
        "authorizationEndpoint": at["authorizationEndpoint"], "tokenEndpoint": at["tokenEndpoint"],
        "registrationEndpoint": at["registrationEndpoint"], "scopes": at["scopesSupported"],
        "mcpServerUrl": format!("{host}/locked"), "connectorName": "Locked",
    });
    let (_, body) = post("/mcp-oauth/authorize", "cici", ask.clone()).await;
    let url = reqwest::Url::parse(body["data"]["authorizationUrl"].as_str().unwrap_or_else(|| panic!("{body}"))).unwrap();
    let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!((query["client_id"].as_str(), query["redirect_uri"].as_str(), query["scope"].as_str()), ("c1", "http://api.test/mcp", "read"));
    let finish = async |user: &str, code: &str| {
        let body = json!({ "code": code, "state": query["state"] });
        service.send(Method::POST, "/connectors/mcp-oauth/finish", user, body).await
    };
    assert_eq!(finish("ani", "good").await.0, 400, "it is not theirs");
    assert_eq!(finish("cici", "bad").await.0, 400);
    let (code, body) = finish("cici", "good").await;
    assert_eq!((code, &body["data"]["connectorName"]), (200, &json!("Locked")), "{body}");
    let id = body["data"]["connectorId"].as_str().unwrap();
    // The server does not take the access that it gave first, so it is renewed, once.
    let path = format!("/{id}/test");
    let (one, two) = tokio::join!(post(&path, "cici", json!({})), post(&path, "cici", json!({})));
    assert_eq!((&one.1["data"]["success"], &two.1["data"]["success"]), (&json!(true), &json!(true)), "{one:?} {two:?}");
    let saved: Value = serde_json::from_str(secret(id).await["text"].as_str().unwrap()).unwrap();
    assert_eq!((&saved["access_token"], &saved["refresh_token"], &saved["client_id"]), (&json!("t2"), &json!("r2"), &json!("c1")));
    assert_eq!(get(&format!("/{id}"), "cici").await.1["data"]["scope"], "user", "only admins add them for everybody");
    ask["authorizationEndpoint"] = "javascript:alert(1)".into();
    assert_eq!(post("/mcp-oauth/authorize", "cici", ask).await.0, 502);
    drop(app);
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn apps_use_what_is_connected() {
    let Some(service) = Service::with(None).await else { return };
    service.seed().await;
    let root = service.write(PROJECT, &[("package.json", b"{}")]);
    let host = format!("http://{}", common::listen("127.0.0.1:0", tool_server()).await);
    let base = "/__doable/connector-proxy";
    let add = async |name: &str, scope: &str, user: char, path: &str, auth: &str| {
        const QUERY: &str = "
            INSERT INTO mcp_connectors (workspace_id, created_by, scope, name, transport_type, server_url, status, auth_type)
            VALUES ('10000000-0000-4000-8000-000000000001', ('00000000-0000-4000-8000-00000000000' || $1::text)::uuid,
              $2::text::mcp_connector_scope, $3, 'streamable_http', $4, 'active', $5::text::mcp_auth_type) RETURNING id";
        let row = service.db.one(QUERY, rigo_api::params![user.to_string(), scope, name, format!("{host}{path}"), auth]).await;
        row.unwrap().unwrap()["id"].as_str().unwrap().to_owned()
    };
    let shared = add("Shared", "workspace", 'a', "/mcp", "none").await;
    add("Locked", "workspace", 'a', "/locked", "none").await;
    add("Lost", "workspace", 'a', "/locked", "oauth2").await;
    let private = add("Of Cici too", "user", 'c', "/mcp", "none").await;
    let ask = async |path: &str, token: &str, origin: &str, props: Value| {
        let mut request = service.request(Method::POST, &format!("{base}/{path}")).bearer_auth(token);
        if !origin.is_empty() {
            request = request.header("origin", origin);
        }
        let answer = request.json(&json!({ "props": props })).send().await.unwrap();
        let from = answer.headers()["access-control-allow-origin"].to_str().unwrap().to_owned();
        (answer.status().as_u16(), answer.json::<Value>().await.unwrap(), from)
    };
    let app = common::token("app");

    let (code, body, from) = ask("mcp/mcp_shared_send", &app, "https://shop.example", json!({ "a": 1 })).await;
    assert_eq!((code, &body["data"], &*from), (200, &json!({ "a": 1 }), "https://shop.example"), "{body}");
    let (_, body, from) = ask("mcp/mcp_shared_fail", &app, "", json!({ "a": 1 })).await;
    assert_eq!((&body["success"], &body["error"]["code"], &*from), (&json!(false), &json!("MCP_TOOL_ERROR"), "*"), "{body}");
    let (code, body, _) = ask("mcp/mcp_locked_send", &app, "", json!({})).await;
    assert_eq!((code, &body["error"]["loginUrl"]), (200, &json!("https://sign.example/in")), "{body}");
    assert_eq!(ask("mcp/mcp_lost_send", &app, "", json!({})).await.1["error"]["code"], "AUTH_REQUIRED");
    assert_eq!(ask("mcp/mcp_of_cici_too_send", &app, "", json!({})).await.0, 404, "it is only for cici");
    let (_, body, _) = ask("mcp/mcp_doable_per_app_database_data_query", &app, "", json!({ "sql": "SELECT 1 AS one" })).await;
    assert_eq!(body["data"]["rows"], json!([{ "one": 1 }]), "{body}");

    let (code, body, _) = ask("openai/ask", &app, "", json!({ "b": 2 })).await;
    let given = &body["data"];
    assert_eq!((code, &given["props"]["b"], &given["projectId"]), (200, &json!(2), &json!(PROJECT)), "{body}");
    assert_eq!(given["auth"], json!({ "secret_text": "k" }));
    assert_eq!(ask("openai/fail", &app, "", json!({})).await.1["error"]["message"], "It is broken");
    let listed = service.request(Method::GET, &format!("{base}/available")).bearer_auth(&app).send().await.unwrap();
    let listed: Value = listed.json().await.unwrap();
    assert_eq!((&listed["integrations"][0]["id"], &listed["integrations"][0]["actions"][0]["name"]), (&json!("openai"), &json!("ask")));
    // A project may name the only ones, and a file that is broken names none.
    for (list, code) in [(r#"{"allow":[{"integration":"openai","action":"ask"}]}"#, 200), ("{", 403)] {
        std::fs::create_dir_all(root.join(".doable")).unwrap();
        std::fs::write(root.join(".doable/connector-allowlist.json"), list).unwrap();
        assert_eq!(ask("openai/ask", &app, "", json!({})).await.0, code);
        assert_eq!(ask("openai/other", &app, "", json!({})).await.0, 403);
    }

    // With keys of a published app.
    let keys = format!("/projects/{PROJECT}/api-keys");
    let new = async |body: Value| service.send(Method::POST, &keys, "ani", body).await.1["key"].as_str().unwrap().to_owned();
    let page = new(json!({ "allowed_tools": ["mcp_shared_send"], "allowed_origins": ["https://shop.example"] })).await;
    let server = new(json!({ "tier": "server", "allowed_origins": ["https://shop.example"] })).await;
    let tool = "mcp/mcp_shared_send";
    assert_eq!(ask(tool, &page, "https://www.shop.example", json!({})).await.0, 200);
    assert_eq!(ask(tool, &page, "https://evil.example", json!({})).await.1["error"]["code"], "ORIGIN_NOT_ALLOWED");
    assert_eq!(ask(tool, &page, "", json!({})).await.1["error"]["code"], "ORIGIN_REQUIRED");
    assert_eq!(ask("mcp/mcp_shared_fail", &page, "https://shop.example", json!({})).await.1["error"]["code"], "TOOL_NOT_ALLOWED");
    assert_eq!(ask(tool, &server, "", json!({})).await.0, 200);
    assert_eq!(ask(tool, "dpk_c_unknown", "", json!({})).await.0, 401);
    // The limit is of the project, whoever asks.
    let limit = json!({ "rateLimitPerMinute": 3 });
    service.db.all("UPDATE projects SET connector_settings = $2 WHERE id = $1", rigo_api::params![PROJECT, rigo_api::db::json(&limit)]).await.unwrap();
    assert_eq!(ask(tool, &server, "", json!({})).await.1["error"]["code"], "RATE_LIMITED");
    let noted = "SELECT status, count(*)::int AS count FROM connector_audit GROUP BY 1 ORDER BY 1";
    let noted = service.db.all(noted, &[]).await.unwrap();
    assert_eq!(noted.iter().map(|row| row["status"].as_str().unwrap()).collect::<Vec<_>>(), ["denied", "error", "ok"]);
    service.db.all("UPDATE projects SET deleted_at = now() WHERE id = $1", rigo_api::params![PROJECT]).await.unwrap();
    for token in [&app, &server] {
        assert_eq!(ask(tool, token, "", json!({})).await.0, 401, "the project is gone");
    }
    service.db.all("UPDATE projects SET deleted_at = NULL WHERE id = $1", rigo_api::params![PROJECT]).await.unwrap();

    // What tools show in the chat uses them as well.
    let chat = async |user: &str, id: &str, tool: &str| {
        let body = json!({ "connectorId": id, "toolName": tool, "params": { "a": 1 } });
        service.send(Method::POST, &format!("/projects/{PROJECT}/chat/mcp-call"), user, body).await.1
    };
    assert_eq!(chat("ani", &shared, "send").await["content"][0]["text"], r#"{"a":1}"#);
    assert_eq!(chat("ani", &private, "send").await["error"], "Connector not found");
    assert_eq!(chat("cici", &private, "send").await["success"], true);
    // A picture goes into the project, but not by someone who may only look.
    let picture = root.join("public/infographics/job_1.jpg");
    assert!(chat("cici", &shared, "generate_infographic").await["content"][0]["text"].as_str().unwrap().contains("localhost"));
    assert!(!picture.exists());
    let text = chat("ani", &shared, "generate_infographic").await["content"][0]["text"].as_str().unwrap().to_owned();
    assert!(text.contains(r#""image_url":"infographics/job_1.jpg""#), "{text}");
    assert_eq!(std::fs::read(&picture).unwrap(), b"picture");

    let name = format!("{PROJECT}.mp3");
    std::fs::write(service.projects.join(&name), "sound").unwrap();
    let sound = service.request(Method::GET, &format!("/files/integration/{name}")).send().await.unwrap();
    assert_eq!((sound.headers()["content-type"].to_str().unwrap(), sound.headers()["content-length"].to_str().unwrap()), ("audio/mpeg", "5"));
    assert_eq!(sound.text().await.unwrap(), "sound");
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_brings_cookies_to_notebooklm() {
    use axum::{Json, Router, extract::Query, http::StatusCode, routing::{get, post}};
    let notebooks = Router::new()
        .route("/sync-cookies", post(|Json(body): Json<Value>| async move { (StatusCode::CREATED, Json(body)) }))
        .route("/auth-events", get(|Query(query): Query<std::collections::HashMap<String, String>>| async move {
            format!("data: {}\n\n", query["user_token"])
        }));
    let url = format!("http://{}", common::listen("127.0.0.1:0", notebooks).await);
    let Some(service) = Service::with_github(&url).await else { return };
    let sent = service.request(Method::POST, "/sync-cookies").json(&json!({ "a": 1 })).send().await.unwrap();
    assert_eq!((sent.status().as_u16(), sent.json::<Value>().await.unwrap()), (201, json!({ "a": 1 })));
    let heard = service.request(Method::GET, "/auth-events?user_token=a%20b").send().await.unwrap();
    assert_eq!(heard.headers()["content-type"], "text/event-stream");
    assert_eq!(heard.text().await.unwrap(), "data: a b\n\n");
    service.stop().await;
}

#[tokio::test]
async fn apps_talk_to_the_ai_of_their_workspace() {
    use axum::{Json, Router, http::{HeaderMap, StatusCode}, response::IntoResponse, routing::post};
    let model = Router::new()
        .route("/v1/chat/completions", post(|headers: HeaderMap, Json(asked): Json<Value>| async move {
            assert_eq!(headers["authorization"], "Bearer sk-shop");
            let last = asked["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap().to_owned();
            if last == "fail" {
                return (StatusCode::PAYMENT_REQUIRED, "no money").into_response();
            }
            if asked["stream"] == false {
                let said = format!("<think>secret</think> {}", asked["messages"]);
                let usage = json!({ "prompt_tokens": 7, "completion_tokens": asked["max_tokens"] });
                return Json(json!({ "choices": [{ "message": { "content": said } }], "usage": usage })).into_response();
            }
            let mut body = String::new();
            for part in ["Ha", "lo <th", "ink>sec", "ret</think>", "dunia é"] {
                body.push_str(&format!("data: {}\r\n\r\n", json!({ "choices": [{ "delta": { "content": part } }] })));
            }
            if last == "break" {
                body.push_str("data: {\"error\":{\"message\":\"overloaded\"}}\n\n");
            }
            body.push_str("data: [DONE]\n\n");
            ([("content-type", "text/event-stream")], body).into_response()
        }))
        .route("/v1/embeddings", post(|Json(asked): Json<Value>| async move {
            if asked["dimensions"].is_number() {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let count = asked["input"].as_array().unwrap().len();
            let list = vec![json!({ "embedding": [0.5, 1, 2] }); count];
            Json(json!({ "data": list, "usage": { "prompt_tokens": 3 } })).into_response()
        }))
        .route("/claude/v1/messages", post(|headers: HeaderMap, Json(asked): Json<Value>| async move {
            assert_eq!((&headers["x-api-key"], &headers["anthropic-version"]), (&"sk-shop".parse().unwrap(), &"2023-06-01".parse().unwrap()));
            let events = [
                json!({ "type": "message_start", "message": { "usage": { "input_tokens": 11, "output_tokens": 1 } } }),
                json!({ "type": "content_block_delta", "delta": { "type": "thinking_delta", "thinking": "hm" } }),
                json!({ "type": "content_block_delta", "delta": { "type": "text_delta", "text": asked["system"] } }),
                json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 5 } }),
            ];
            events.map(|event| format!("event: x\ndata: {event}\n\n")).concat()
        }));
    let Some(service) = seeded().await else { return };
    let host = format!("http://{}", common::listen("127.0.0.1:0", model).await);
    let run = async |query: &'static str, params: &[rigo_api::db::Param]| service.db.all(query, params).await.unwrap();
    const PROVIDER: &str = "e2000000-0000-4000-8000-000000000001";
    run("UPDATE ai_providers SET role = 'both', base_url = $1, encrypted_api_key = pgp_sym_encrypt('sk-shop', 'doable-dev-encryption-key') WHERE id = $2",
        rigo_api::params![format!("{host}/v1/"), PROVIDER]).await;
    run("INSERT INTO workspace_ai_settings (workspace_id, default_source, default_provider_id, default_provider_model, default_embedding_provider_id)
         VALUES ('10000000-0000-4000-8000-000000000001', 'custom', $1, 'gpt-x', $1) ON CONFLICT (workspace_id) DO UPDATE SET
         default_source = 'custom', default_provider_id = $1, default_provider_model = 'gpt-x', default_embedding_provider_id = $1",
        rigo_api::params![PROVIDER]).await;
    run("DELETE FROM user_ai_preferences", &[]).await;
    run("DELETE FROM ai_usage_log", &[]).await;
    run("INSERT INTO project_ai_settings (project_id, workspace_id, system_prompt) VALUES ($1, '10000000-0000-4000-8000-000000000001', 'Be kind')
         ON CONFLICT (project_id) DO UPDATE SET system_prompt = 'Be kind', model_allowlist = NULL, enabled = true",
        rigo_api::params![PROJECT]).await;
    let ask = async |token: &str, op: &str, body: Value| {
        let request = service.request(Method::POST, &format!("/__doable/ai/{op}")).bearer_auth(token);
        let answer = request.header("x-doable-app-user", "tamu").json(&body).send().await.unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    };
    let events = |text: &str| -> Vec<Value> {
        let lines = text.split("\n\n").filter_map(|line| line.strip_prefix("data: ")).filter(|line| *line != "[DONE]");
        lines.map(|line| serde_json::from_str(line).unwrap()).collect()
    };
    let say = |text: &str| json!({ "messages": [{ "role": "user", "content": text }] });
    let app = common::token("app");

    let (code, body) = ask(&app, "chat", say("Hi")).await;
    assert!(code == 200 && body.ends_with("data: [DONE]\n\n"), "{body}");
    let told = events(&body);
    let text: String = told.iter().filter(|event| event["type"] == "text_delta").map(|event| event["data"].as_str().unwrap()).collect();
    assert_eq!((&told[0]["type"], &*text), (&json!("status"), "Halo dunia é"));
    // "Be kind Hi" and all that was said, which the service did not count.
    assert_eq!(told.last().unwrap()["data"]["usage"], json!({ "prompt_tokens": 3, "completion_tokens": 9 }));
    let mut whole = say("Hi");
    whole["stream"] = false.into();
    whole["max_tokens"] = 5.into();
    let (_, body) = ask(&app, "chat", whole.clone()).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["usage"], json!({ "prompt_tokens": 7, "completion_tokens": 5 }));
    let sent: Value = serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
    assert_eq!(sent[0], json!({ "role": "system", "content": "Be kind" }));
    let failed = events(&ask(&app, "chat", say("fail")).await.1);
    assert_eq!(failed.last().unwrap()["data"], "Provider HTTP 402: no money");
    let broken = events(&ask(&app, "chat", say("break")).await.1);
    assert_eq!(broken.last().unwrap()["data"], "overloaded");
    let (code, body) = ask(&app, "embed", json!({ "texts": ["a", "b"] })).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((code, &body["vectors"], &body["dimensions"]), (200, &json!([[0.5, 1, 2], [0.5, 1, 2]]), &json!(3)), "{body}");

    // Only a server can say who uses the app, and only then there is a limit for each.
    let keys = format!("/projects/{PROJECT}/api-keys");
    let new = async |body: Value| service.send(Method::POST, &keys, "ani", body).await.1["key"].as_str().unwrap().to_owned();
    let server = new(json!({ "tier": "server" })).await;
    let narrow = new(json!({ "tier": "server", "allowed_tools": ["ai.embed"] })).await;
    assert_eq!(ask(&server, "chat", whole.clone()).await.0, 200);
    let used = run("SELECT mode, app_user_id, total_tokens, embed_dims, is_flagged_abuse FROM ai_usage_log ORDER BY created_at", &[]).await;
    let used: Vec<_> = used.iter().map(|row| (row["mode"].as_str().unwrap(), row["app_user_id"].as_str(), row["total_tokens"].as_i64().unwrap())).collect();
    assert_eq!(used, [
        ("runtime-chat", None, 12), ("runtime-chat", None, 12), ("runtime-chat", None, 13), ("runtime-embed", None, 3),
        ("runtime-chat", Some("tamu"), 12),
    ]);
    run("UPDATE project_ai_settings SET per_user_budget_tokens = 19 WHERE project_id = $1", rigo_api::params![PROJECT]).await;
    let (code, body) = ask(&server, "chat", whole.clone()).await;
    assert!(code == 402 && body.contains("Per-user"), "{body}");
    assert_eq!(ask(&app, "chat", whole.clone()).await.0, 200);
    run("UPDATE project_ai_settings SET budget_tokens = 40 WHERE project_id = $1", rigo_api::params![PROJECT]).await;
    let (code, body) = ask(&app, "chat", whole.clone()).await;
    assert!(code == 402 && body.contains("Project token"), "{body}");
    run("UPDATE project_ai_settings SET budget_tokens = NULL, model_allowlist = '[\"other\"]' WHERE project_id = $1", rigo_api::params![PROJECT]).await;
    assert!(ask(&app, "chat", whole.clone()).await.1.contains("MODEL_NOT_ALLOWED"));
    assert!(ask(&narrow, "chat", whole.clone()).await.1.contains("TOOL_NOT_ALLOWED"));

    run("UPDATE project_ai_settings SET model_allowlist = NULL, thinking_visibility = 'auto' WHERE project_id = $1", rigo_api::params![PROJECT]).await;
    run("UPDATE ai_providers SET provider_type = 'anthropic', base_url = $1 WHERE id = $2", rigo_api::params![format!("{host}/claude"), PROVIDER]).await;
    let told = events(&ask(&app, "chat", say("Hi")).await.1);
    assert_eq!((&told[1]["data"], &told[2]["data"]["usage"]), (&json!("Be kind"), &json!({ "prompt_tokens": 11, "completion_tokens": 5 })));
    run("UPDATE project_ai_settings SET enabled = false WHERE project_id = $1", rigo_api::params![PROJECT]).await;
    assert!(ask(&app, "chat", whole).await.1.contains("AI_DISABLED"));
    service.stop().await;
}

#[tokio::test]
async fn the_key_of_the_setup_is_used_when_nothing_else_is() {
    let Some(service) = seeded().await else { return };
    let app = service.app.clone().unwrap();
    let workspace = "10000000-0000-4000-8000-000000000001".parse().unwrap();
    let find = async || rigo_api::engine::engine(&app, workspace, None).await.map_err(|_| "failed").unwrap();
    service.db.all("DELETE FROM workspace_ai_settings", &[]).await.unwrap();
    assert!(find().await.model.is_none());
    service.db.all("UPDATE platform_ai_defaults SET source = 'custom', provider_id = NULL, provider_model = 'gpt-s'", &[]).await.unwrap();
    let key = app.vault.seal("sk-setup").unwrap();
    service.db.all("INSERT INTO platform_config (key, value) VALUES ('setup.ai_provider_key', $1)", rigo_api::params![rigo_api::db::json(&key.into())]).await.unwrap();
    for _ in 0..2 {
        let found = find().await;
        assert_eq!((found.model.as_deref(), &found.provider.unwrap()["key"]), (Some("gpt-s"), &json!("sk-setup")));
    }
    let added = service.db.all("SELECT id FROM ai_providers WHERE label = 'gpt-s'", &[]).await.unwrap();
    assert_eq!(added.len(), 1);
    drop(app);
    service.stop().await;
}

#[tokio::test]
async fn apps_have_accounts_of_their_own() {
    let Some(service) = seeded().await else { return };
    let app = common::token("app");
    let ask = async |op: &str, email: &str, password: &str| {
        let request = service.request(Method::POST, &format!("/__doable/auth/{op}")).bearer_auth(&app);
        let answer = request.json(&json!({ "email": email, "password": password })).send().await.unwrap();
        let cookie = answer.headers().get("set-cookie").map(|cookie| cookie.to_str().unwrap().split(';').next().unwrap().to_owned());
        (answer.status().as_u16(), answer.json::<Value>().await.unwrap(), cookie)
    };
    // One of those who come at once owns the app.
    let (a, b, c) = tokio::join!(
        ask("signup", "a@example.com", "Rahasia123"), ask("signup", "b@example.com", "Rahasia123"),
        ask("signup", "a@example.com", "Rahasia123"),
    );
    let mut codes = [a.0, b.0, c.0];
    codes.sort();
    assert_eq!(codes, [200, 200, 409]);
    let admins = "SELECT count(*)::int AS count FROM app_end_users WHERE is_admin";
    assert_eq!(service.db.one(admins, &[]).await.unwrap().unwrap()["count"], 1);

    let (_, body, cookie) = ask("login", "b@example.com", "Rahasia123").await;
    let token = body["token"].as_str().unwrap();
    let me = async |name: &str, value: &str| {
        let request = service.request(Method::GET, "/__doable/auth/me").bearer_auth(&app).header(name, value);
        request.send().await.unwrap().json::<Value>().await.unwrap()["user"]["email"].clone()
    };
    assert_eq!(me("cookie", &format!("a=b; {}", cookie.unwrap())).await, "b@example.com");
    assert_eq!(me("x-doable-app-session", token).await, "b@example.com");
    assert_eq!(me("x-doable-app-session", &common::token("ani")).await, Value::Null);
    // It is no key to the platform, whatever address they gave.
    let folders = "/folders?workspaceId=10000000-0000-4000-8000-000000000001";
    assert_eq!(service.request(Method::GET, folders).bearer_auth(token).send().await.unwrap().status(), 401);
    service.db.all("DELETE FROM projects WHERE id = $1", rigo_api::params![PROJECT]).await.unwrap();
    assert!(service.db.all("SELECT id FROM app_end_users", &[]).await.unwrap().is_empty());
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn apps_have_a_database() {
    use rigo_api::params;
    let Some(service) = Service::start().await else { return };
    service.seed().await;
    let root = service.write(PROJECT, &[("package.json", b"{}")]);
    let key = "dpk_s_test";
    const KEY: &str = "
        INSERT INTO project_api_keys (project_id, key_hash, key_prefix, tier, created_by, allowed_tools)
        VALUES ($1, $2, 'dpk_s_test', 'server', '00000000-0000-4000-8000-00000000000a', '{data.query,data.exec}')";
    service.db.all(KEY, params![PROJECT, rigo_api::database::hash(key)]).await.unwrap();
    let ask = async |op: &str, token: &str, user: &str, body: Value| {
        let request = service.request(Method::POST, &format!("/__doable/data/{op}")).bearer_auth(token);
        let answer = request.header("x-doable-data-api", "1").header("x-doable-app-user", user).json(&body).send().await.unwrap();
        (answer.status().as_u16(), answer.json::<Value>().await.unwrap())
    };
    const TABLES: &str = "
        CREATE TABLE notes (id serial, owner_id text DEFAULT current_setting('app.user_id', true), body text, cost numeric);
        ALTER TABLE notes ENABLE ROW LEVEL SECURITY;
        ALTER TABLE notes FORCE ROW LEVEL SECURITY;
        CREATE POLICY own ON notes USING (owner_id = current_setting('app.user_id', true));";
    let (code, made) = ask("exec", key, "", json!({ "sql": TABLES })).await;
    assert_eq!(code, 200, "{made}");
    let app = common::token("app");
    let add = async |user: &str, body: &str| {
        let asked = json!({ "sql": "INSERT INTO notes (body, cost) VALUES ($1, 1.50)", "params": [body] });
        assert_eq!(ask("query", key, user, asked).await.1["rowCount"], 1);
    };
    add("ani", "one").await;
    add("ani", "two").await;
    add("budi", "three").await;

    // Everybody sees their own rows. Only a server can say who its visitor is.
    let all = json!({ "sql": "SELECT body, cost, id::bigint AS id FROM notes ORDER BY id; -- all" });
    let (_, answer) = ask("query", key, "ani", all.clone()).await;
    assert_eq!(answer["rows"], json!([{ "body": "one", "cost": 1.5, "id": 1 }, { "body": "two", "cost": 1.5, "id": 2 }]), "{answer}");
    assert_eq!(ask("query", &app, "budi", all.clone()).await.1["rows"], json!([]));
    let claim = json!({ "sql": "SELECT body FROM notes", "elevated": true, "app_user_id": "ani" });
    assert_eq!(ask("query", &app, "", claim).await.1["rows"], json!([]));
    // Nor can a query say so, or stop the rules.
    for trick in [
        "SELECT set_config('app.user_id', 'ani', true), query_to_xml('SELECT * FROM notes', true, false, '')",
        "SELECT set_config('role', 'none', true), query_to_xml('SELECT * FROM notes', true, false, '')",
        "UPDATE pg_settings SET setting = 'ani' WHERE name = 'app.user_id'",
    ] {
        let (code, answer) = ask("query", key, "budi", json!({ "sql": trick })).await;
        assert_eq!((code, &answer["error"]["code"]), (403, &json!("RLS_VIOLATION")), "{trick}: {answer}");
    }
    let one = json!({ "sql": "SELECT body FROM notes", "row_cap": 1 });
    let (_, answer) = ask("query", key, "ani", one).await;
    assert_eq!((&answer["rowCount"], &answer["truncated"]), (&json!(1), &json!(true)));
    let wrong = [
        ("SELECT nope", 400), ("DROP TABLE notes", 400), ("SELECT 1; SELECT 2", 400), ("SELECT repeat('a', 9000000)", 503),
        ("INSERT INTO notes (owner_id) VALUES ('ani')", 403),
    ];
    for (query, status) in wrong {
        let (code, answer) = ask("query", key, "budi", json!({ "sql": query })).await;
        assert_eq!(code, status, "{query}: {answer}");
    }
    assert_eq!(ask("schema", key, "", json!({})).await.1["error"]["code"], "TOOL_NOT_ALLOWED");
    assert_eq!(ask("exec", &app, "", json!({ "sql": "SELECT 1" })).await.1["error"]["code"], "TIER_INSUFFICIENT");

    // One that takes too long is stopped, and the next one is answered.
    let slow = json!({ "sql": "SELECT count(*) FROM generate_series(1, 1000000000)", "timeout_ms": 500 });
    let (code, answer) = ask("query", key, "ani", slow).await;
    assert_eq!((code, &answer["error"]["code"]), (408, &json!("TIMEOUT")), "{answer}");
    let (_, answer) = ask("query", key, "ani", all.clone()).await;
    assert_eq!(answer["rowCount"], 2, "what was written is still there: {answer}");

    let noted = "SELECT count(*)::int AS count FROM connector_audit WHERE integration = 'doable.data' AND status = 'error'";
    assert_eq!(service.db.one(noted, &[]).await.unwrap().unwrap()["count"], 9);
    let path = format!("/projects/{PROJECT}/data");
    assert_eq!(service.send(Method::GET, &format!("{path}/migrations"), "ani", json!({})).await.1, json!({ "migrations": [] }));
    let databases = &service.app.as_ref().unwrap().databases;
    databases.stop(PROJECT.parse().unwrap()).await;
    assert_eq!(databases.count(), 0);
    assert_eq!(service.send(Method::POST, &format!("{path}/reset"), "ani", json!({})).await.1["dropped"], 1);
    let (_, answer) = ask("query", key, "ani", all).await;
    assert_eq!(answer["error"]["code"], "SYNTAX", "there is no such table any more: {answer}");
    // Nothing is made where a link leads to.
    databases.stop(PROJECT.parse().unwrap()).await;
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::rename(root.join(".doable"), elsewhere.path().join("data")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), root.join(".doable")).unwrap();
    assert_eq!(ask("query", key, "ani", json!({ "sql": "SELECT 1" })).await.0, 503);
    assert!(!elsewhere.path().join("app.db").exists());
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn projects_are_published_one_at_a_time() {
    let Some(service) = Service::start().await else { return };
    service.seed().await;
    let forget = "WITH gone AS (DELETE FROM project_runtime) UPDATE projects SET subdomain = NULL, published_url = NULL WHERE id = $1";
    service.db.all(forget, rigo_api::params![PROJECT]).await.unwrap();
    let folder = service.write_vite(PROJECT);
    let sites = std::path::PathBuf::from(&service.app.as_ref().unwrap().sites.folder);
    let path = |end: &str| format!("/deploy/{PROJECT}{end}");
    let send = async |method: Method, end: &str, user: &str, body: Value| service.send(method, &path(end), user, body).await;

    // Only those who can change a project, and only one at a time.
    assert_eq!(send(Method::POST, "", "budi", json!({})).await.0, 404);
    assert_eq!(send(Method::POST, "", "cici", json!({})).await.0, 403);
    assert_eq!(send(Method::DELETE, "/publish", "ani", json!({})).await.0, 409);
    assert_eq!(send(Method::POST, "", "ani", json!({ "environment": "x" })).await.0, 400);
    let (a, b) = tokio::join!(send(Method::POST, "", "ani", json!({})), send(Method::POST, "/publish", "ani", json!({})));
    let (done, busy) = if a.0 == 200 { (a, b) } else { (b, a) };
    assert_eq!((done.0, busy.0), (200, 409), "{done:?}");
    let first = done.1["data"]["deploymentId"].clone();
    assert_eq!(busy.1["deploymentId"], first);

    // Without names of their own, sites are under the address of the server.
    let (_, shown) = send(Method::GET, "/status", "ani", Value::Null).await;
    let name = shown["subdomain"].as_str().unwrap().to_owned();
    assert!(name.starts_with("shop-") && name.len() == 10, "{name}");
    assert_eq!((&done.1["data"]["url"], &shown["publishedUrl"]), (&json!(format!("http://app.test/sites/{name}/")), &done.1["data"]["url"]));
    let read = |path: std::path::PathBuf| std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let page = read(sites.join(&name).join("index.html"));
    let code: Value = serde_json::from_str(&read(sites.join(&name).join("assets/a.js"))).unwrap();
    let key = code["key"].as_str().unwrap();
    assert!(page.contains(&format!("TOKEN=\"{key}\"")) && page.ends_with(&format!("/sites/{name}/")), "{page}");
    assert_eq!((&code["mode"], &code["database"]), (&json!("production"), &Value::Null));
    let made = "SELECT allowed_origins[1] AS origin FROM project_api_keys WHERE key_prefix = $1";
    assert_eq!(service.db.one(made, rigo_api::params![&key[..8]]).await.unwrap().unwrap()["origin"], "http://app.test");
    let noted = "SELECT count(*)::int AS count FROM deployment_artifacts a JOIN deployments d ON d.id = a.deployment_id WHERE d.id = $1";
    let id = first.as_str().unwrap();
    assert_eq!(service.db.one(noted, rigo_api::params![id]).await.unwrap().unwrap()["count"], 2);

    // The stream says the same, and nobody sees what is secret.
    std::fs::write(folder.join("broken"), "").unwrap();
    let request = service.request(Method::POST, &path("/stream")).bearer_auth(common::token("ani"));
    let text = request.json(&json!({ "environment": "preview" })).send().await.unwrap().text().await.unwrap();
    let mut kinds: Vec<_> = text.lines().filter_map(|line| line.strip_prefix("event: ")).collect();
    kinds.dedup();
    assert_eq!(kinds, ["status", "log", "error", "done"], "{text}");
    assert!(text.contains("Error: it is broken") && text.contains("Build exited with code 3"), "{text}");
    let failed = send(Method::POST, "/publish/preview", "ani", json!({})).await;
    assert_eq!((failed.0, &failed.1["errorCode"]), (422, &json!("build_failed_compile")));
    assert!(sites.join(&name).join("index.html").is_file() && !sites.join(format!("p-{name}")).exists());
    std::fs::remove_file(folder.join("broken")).unwrap();

    let back = format!("/rollback/{id}");
    let (status, again) = send(Method::POST, &back, "ani", json!({})).await;
    assert_eq!((status, &again["data"]["rolledBackTo"]), (200, &first), "{again}");
    let (_, history) = send(Method::GET, "/history", "cici", Value::Null).await;
    let states: Vec<_> = history["data"].as_array().unwrap().iter().take(4).map(|one| one["status"].as_str().unwrap()).collect();
    assert_eq!(states, ["live", "failed", "failed", "live"]);
    // The second time it has the same key.
    assert_eq!(read(sites.join(&name).join("index.html")), page);

    // Only its own folders go.
    let own = [format!("t-{name}/live"), format!("t-p-{name}/live"), name.clone(), format!("p-{name}"), "t-other/live".to_owned()];
    for name in &own {
        std::fs::create_dir_all(sites.join(name)).unwrap();
    }
    let (status, gone) = send(Method::DELETE, "/publish", "ani", json!({})).await;
    assert_eq!((status, &gone["data"]["filesError"], &gone["data"]["dnsError"]), (200, &Value::Null, &Value::Null));
    assert_eq!(gone["data"]["removedHostnames"], json!([format!("t-{name}.sites.example"), format!("t-p-{name}.sites.example")]));
    let left: Vec<_> = std::fs::read_dir(&sites).unwrap().map(|one| one.unwrap().file_name()).collect();
    assert_eq!(left, ["t-other"]);
    let (_, shown) = send(Method::GET, "/status", "ani", Value::Null).await;
    assert_eq!((&shown["publishedUrl"], &shown["subdomain"]), (&Value::Null, &json!(name)));

    // A site goes with its project.
    let site = sites.join(format!("t-{name}"));
    std::fs::create_dir_all(site.join("live")).unwrap();
    assert_eq!(service.send(Method::DELETE, &format!("/projects/{PROJECT}"), "ani", json!({})).await.0, 200);
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if !site.exists() {
            break;
        }
    }
    assert!(!site.exists());
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn projects_with_a_server_are_published() {
    let Some(service) = Service::start().await else { return };
    service.seed().await;
    let change = "
        WITH gone AS (DELETE FROM project_runtime)
        UPDATE projects SET subdomain = NULL, published_url = NULL, framework_id = 'nextjs-app' WHERE id = $1";
    service.db.all(change, rigo_api::params![PROJECT]).await.unwrap();
    let folder = service.write(PROJECT, &[
        ("package.json", br#"{"name":"shop"}"#), ("version", b"one"), ("node_modules/next/package.json", b"{}"),
        ("node_modules/next/dist/bin/next", include_bytes!("next.cjs")),
    ]);
    let publish = async |end: &str| service.send(Method::POST, &format!("/deploy/{PROJECT}{end}"), "ani", json!({})).await;
    let runtime = async || service.send(Method::GET, &format!("/projects/{PROJECT}/runtime"), "ani", Value::Null).await.1["data"].clone();
    let ask = async |runtime: &Value| {
        let url = format!("http://{}/", runtime["listen_addr"].as_str().unwrap());
        let said: Value = reqwest::get(url).await.unwrap().json().await.unwrap();
        said
    };

    let (status, done) = publish("").await;
    assert_eq!(status, 200, "{done}");
    let url = done["data"]["url"].as_str().unwrap();
    assert!(url.starts_with("https://t-shop-") && url.ends_with(".sites.example"), "{url}");
    let first = runtime().await;
    assert_eq!((&first["state"], &first["runtime_kind"]), (&json!("running"), &json!("process")));
    let said = ask(&first).await;
    assert_eq!((&said["version"], &said["env"]["NODE_ENV"]), (&json!("one"), &json!("production")));
    assert_eq!(said["env"]["DATABASE_URL"], Value::Null);
    if rustix_is_root() {
        assert!(said["user"].as_u64().unwrap() >= 10_001, "{said}");
    }
    let (_, logs) = service.send(Method::GET, &format!("/projects/{PROJECT}/runtime/logs"), "ani", Value::Null).await;
    assert_eq!(logs["data"], json!(["listening"]));

    // The new server has the port of the old one.
    std::fs::write(folder.join("version"), "two").unwrap();
    assert_eq!(publish("").await.0, 200);
    let second = runtime().await;
    assert_eq!((&second["listen_addr"], second["systemd_unit"] == first["systemd_unit"]), (&first["listen_addr"], false));
    assert_eq!(ask(&second).await["version"], "two");
    // There is only one, which is not that of a preview.
    let (status, refused) = publish("/publish/preview").await;
    assert_eq!(status, 500);
    assert!(refused["data"]["errorMessage"].as_str().unwrap().contains("there can only be one"), "{refused}");
    // One that does not start leaves the old one.
    std::fs::write(folder.join("silent"), "").unwrap();
    let (status, failed) = publish("").await;
    assert_eq!(status, 500);
    assert!(failed["data"]["errorMessage"].as_str().unwrap().contains("it is broken"), "{failed}");
    let third = runtime().await;
    assert_eq!((&third["state"], ask(&third).await["version"].clone()), (&json!("running"), json!("two")));

    // It is started again when it ends, but not when somebody stopped it.
    let watch = tokio::spawn(rigo_api::deploy::server::watch(service.app.clone().unwrap()));
    let end = format!("http://{}/end", third["listen_addr"].as_str().unwrap());
    assert!(reqwest::get(&end).await.is_err());
    watch.abort();
    let watch = tokio::spawn(rigo_api::deploy::server::watch(service.app.clone().unwrap()));
    let mut again = Value::Null;
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        again = runtime().await;
        if again["systemd_unit"] != third["systemd_unit"] {
            break;
        }
    }
    assert_eq!((&again["state"], &again["fail_count"]), (&json!("running"), &json!(1)));
    assert_eq!(ask(&again).await["version"], "two");
    watch.abort();
    let stop = format!("/admin/runtime/{PROJECT}/stop");
    let (status, stopped) = service.send(Method::POST, &stop, "dodi", json!({})).await;
    assert_eq!(status, 200, "{stopped}");
    assert!(reqwest::get(&end).await.is_err());
    assert_eq!(runtime().await["state"], "stopped");
    let (status, started) = service.send(Method::POST, &format!("/projects/{PROJECT}/runtime/restart"), "ani", json!({})).await;
    assert_eq!(status, 200, "{started}");
    let last = runtime().await;
    assert_eq!(ask(&last).await["version"], "two");

    // It goes with its project.
    assert_eq!(service.send(Method::DELETE, &format!("/projects/{PROJECT}"), "ani", json!({})).await.0, 200);
    let mut gone = false;
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        gone = reqwest::get(&end).await.is_err() && !folder.exists();
        if gone {
            break;
        }
    }
    assert!(gone);
    service.stop().await;
}

fn rustix_is_root() -> bool {
    std::os::unix::fs::MetadataExt::uid(&std::fs::metadata("/proc/self").unwrap()) == 0
}

#[tokio::test(flavor = "multi_thread")]
async fn previews_are_started_and_measured() {
    let Some(service) = Service::start().await else { return };
    service.seed().await;
    service.write_vite(PROJECT);
    let project = |end: &str| format!("/projects/{PROJECT}{end}");
    let send = async |method: Method, path: &str, user: &str| service.send(method, path, user, Value::Null).await;

    assert_eq!(send(Method::GET, &project("/speed-audit"), "cici").await.0, 409);
    let (_, started) = send(Method::GET, &project("/preview-url"), "cici").await;
    assert_eq!(started["data"], json!({ "running": true, "url": format!("/preview/{PROJECT}/") }));
    let (status, report) = send(Method::GET, &project("/speed-audit"), "cici").await;
    assert_eq!(status, 200);
    let report = &report["data"];
    assert_eq!((&report["bundle"]["js"], &report["bundle"]["css"], &report["bundle"]["total"]), (&json!(300), &json!(0), &json!(300)));
    assert_eq!(report["recommendations"][0]["id"], "large-js");

    assert_eq!(send(Method::POST, &project("/dev-server/restart"), "cici").await.0, 403);
    assert_eq!(send(Method::POST, &project("/dev-server/restart"), "ani").await.1["data"]["running"], true);
    let picture = format!("/thumbnails/{PROJECT}/regenerate");
    assert_eq!(send(Method::POST, &picture, "budi").await.0, 404);
    if rigo_chrome::is_installed() {
        assert_eq!(send(Method::POST, &picture, "ani").await.0, 200);
        let row = service.db.one("SELECT thumbnail_url AS url FROM projects WHERE id = $1", rigo_api::params![PROJECT]).await;
        assert_eq!(row.unwrap().unwrap()["url"], format!("/thumbnails/{PROJECT}.png"));
        let saved = std::fs::read(service.app.as_ref().unwrap().thumbnails.join(format!("{PROJECT}.png"))).unwrap();
        assert_eq!((&saved[1..4], &saved[16..24]), (&b"PNG"[..], &[0, 0, 5, 0, 0, 0, 2, 208][..]), "1280 x 720");
    }

    let (_, servers) = send(Method::GET, "/admin/dev-servers", "dodi").await;
    let server = &servers["data"]["servers"][0];
    assert_eq!(server["projectName"], "Shop");
    assert!(server["memoryBytes"].as_i64().unwrap() > 1 << 20, "{server}");
    assert_eq!(send(Method::DELETE, &format!("/admin/dev-servers/{PROJECT}"), "dodi").await.0, 200);
    assert_eq!(send(Method::GET, "/admin/dev-servers", "dodi").await.1["data"]["servers"], json!([]));
    assert_eq!((&servers["data"]["summary"]["alive"], &servers["data"]["summary"]["ready"]), (&json!(1), &json!(1)));
    let (_, engines) = send(Method::GET, "/admin/copilot-sessions", "dodi").await;
    assert_eq!((&engines["data"]["engines"], &engines["data"]["maxEngines"]), (&json!([]), &json!(20)));
    assert!(engines["data"]["processMemory"]["rss"].as_u64().unwrap() > 1 << 20);
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connections_are_tried_at_their_service() {
    use axum::{Router, http::{HeaderMap, StatusCode}, routing::get};
    let key = |headers: &HeaderMap, name: &str| headers.get(name).is_some_and(|value| value.to_str().unwrap().ends_with("good"));
    let mail = async move |headers: HeaderMap| match key(&headers, "authorization") {
        true => (StatusCode::OK, r#"{"emailAddress":"a@b.example"}"#),
        false => (StatusCode::UNAUTHORIZED, "{}"),
    };
    let gemini = async move |headers: HeaderMap| match key(&headers, "x-goog-api-key") {
        true => (StatusCode::OK, "{}"),
        false => (StatusCode::BAD_REQUEST, r#"{"error":{"message":"API key not valid"}}"#),
    };
    let services = Router::new()
        .route("/www.googleapis.com/gmail/v1/users/me/profile", get(mail))
        .route("/generativelanguage.googleapis.com/v1beta/models", get(gemini))
        .route("/abc.supabase.co/rest/v1/", get(async || (StatusCode::UNAUTHORIZED, "{}")));
    let address = common::listen("127.0.0.1:0", services).await;
    let Some(service) = Service::with_github(&format!("http://{address}")).await else { return };
    service.seed().await;
    // Each as the seed has them: kept for one user, or for all of the workspace.
    const ID: &str = "f9000000-0000-4000-8000-000000000011";
    let path = format!("/integrations/connections/{ID}/test");
    for (integration, access, valid, message) in [
        ("gmail", json!({ "access_token": "good" }), true, "Connected as a@b.example"),
        ("gmail", json!({ "access_token": "bad" }), false, "Access token expired. Try reconnecting."),
        ("gmail", json!({}), false, "No access token found. Try reconnecting."),
        ("google_gemini", json!({ "auth": "good" }), true, "Gemini API key is valid"),
        ("google_gemini", json!({ "apiKey": "bad" }), false, "Invalid or unauthorized Gemini API key (HTTP 400): API key not valid"),
        ("supabase", json!({ "url": "https://abc.supabase.co", "apiKey": "k" }), false, "Supabase API returned 401: Unauthorized"),
        ("supabase", json!({ "url": "https://abc.supabase.co" }), false, "Missing project URL or API key."),
    ] {
        const SET: &str = "
            UPDATE integration_connections SET integration_id = $2, credentials_encrypted = pgp_sym_encrypt($3, $4)
            WHERE id = $1";
        let values = rigo_api::params![ID, integration, access.to_string(), "doable-dev-encryption-key"];
        service.db.all(SET, values).await.unwrap();
        let (status, body) = service.send(Method::POST, &path, "cici", json!({})).await;
        assert_eq!((status, &body["data"]["success"], &body["data"]["message"]), (200, &json!(valid), &json!(message)));
        const READ: &str = "SELECT status, error_message FROM integration_connections WHERE id = $1";
        let row = service.db.one(READ, rigo_api::params![ID]).await.unwrap().unwrap();
        assert_eq!(row["error_message"], if valid { Value::Null } else { json!(message) });
        assert_eq!(row["status"], if valid { "active" } else { "error" });
    }
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_visual_editor_changes_the_source() {
    let Some(service) = Service::start().await else { return };
    service.seed().await;
    let source = "export const A = () => <p className=\"p-2\">Hi</p>;\n";
    let root = service.write(PROJECT, &[("src/A.tsx", source.as_bytes()), ("src/big.tsx", &vec![b' '; 11 << 20])]);
    let path = format!("/projects/{PROJECT}/direct-save");
    let ask = |file: &str, col: i64, changes: Value| json!({
        "sourceLocation": { "file": file, "line": 1, "col": col }, "changes": changes,
    });
    let padding = json!([{ "type": "style", "property": "padding", "value": "16px" }]);
    for (user, wanted) in [("cici", 403), ("dodi", 200)] {
        let (status, body) = service.send(Method::POST, &path, user, ask("src/A.tsx", 23, padding.clone())).await;
        assert_eq!(status, wanted, "{user}: {body}");
    }
    let both = json!([{ "type": "text", "oldText": "Hi", "newText": "Bye" }, { "type": "style", "property": "zoom", "value": "2" }]);
    let (status, body) = service.send(Method::POST, &path, "ani", ask("src/A.tsx", 23, both)).await;
    let reason = "Cannot convert CSS property \"zoom: 2\" to a Tailwind class";
    let applied = json!([{ "type": "text", "success": true },
        { "type": "style", "property": "zoom", "success": false, "reason": reason }]);
    let wanted = json!({ "data": { "success": false, "file": "src/A.tsx", "applied": applied, "failedCount": 1 } });
    assert_eq!((status, body), (207, wanted));
    let now = std::fs::read_to_string(root.join("src/A.tsx")).unwrap();
    assert_eq!(now, "export const A = () => <p className=\"p-4\">Bye</p>;\n");
    assert_eq!(service.send(Method::POST, &path, "ani", ask("node_modules/a/A.tsx", 1, padding.clone())).await.0, 403);
    for file in ["src/none.tsx", "src/big.tsx", "src"] {
        let (status, body) = service.send(Method::POST, &path, "ani", ask(file, 23, padding.clone())).await;
        assert_eq!((status, &body["data"]["failedCount"]), (207, &json!(1)), "{file}");
    }
    for body in [
        json!({}),
        ask("", 1, padding.clone()),
        ask("../A.tsx", 1, padding.clone()),
        ask("src/A.tsx", -1, padding.clone()),
        ask("src/A.tsx", 1, json!([])),
        ask("src/A.tsx", 1, json!([{ "type": "other" }])),
        ask("src/A.tsx", 1, json!([{ "type": "text", "oldText": "a" }])),
        ask("src/A.tsx", 1, json!([{ "type": "style", "property": " ", "value": "a" }])),
        ask("src/A.tsx", 1, Value::from(vec![padding[0].clone(); 101])),
    ] {
        assert_eq!(service.send(Method::POST, &path, "ani", body.clone()).await.0, 400, "{body}");
    }
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn projects_are_made_ready_once() {
    let Some(service) = Service::start().await else { return };
    service.seed().await;
    let root = service.write_vite(PROJECT);
    std::fs::remove_file(root.join("package.json")).unwrap();
    std::fs::create_dir(root.join(".doable")).unwrap();
    std::fs::write(root.join(".doable/notes.md"), "kept").unwrap();
    // So that nothing has to be installed.
    for name in ["react", "react-dom", "clsx", "tailwind-merge", "tailwindcss", "@tailwindcss/vite", "@vitejs/plugin-react"] {
        std::fs::create_dir_all(root.join("node_modules").join(name)).unwrap();
    }
    std::fs::write(root.join("node_modules/tailwindcss/package.json"), r#"{"version":"4.0.0"}"#).unwrap();
    const FILES: &str = "
        INSERT INTO project_files (project_id, file_path, content) VALUES ($1, 'src/own.ts', 'own'), ($1, '.doable/x', 'x')
        ON CONFLICT (project_id, file_path) DO UPDATE SET content = excluded.content";
    service.db.all(FILES, rigo_api::params![PROJECT]).await.unwrap();
    let path = format!("/projects/{PROJECT}/scaffold");
    assert_eq!(service.send(Method::POST, &path, "budi", json!({})).await.0, 404);
    let both = tokio::join!(
        service.send(Method::POST, &path, "ani", json!({})),
        service.send(Method::POST, &path, "cici", json!({})),
    );
    let ((new, first), (old, second)) = if both.0.0 == 201 { both } else { (both.1, both.0) };
    assert_eq!((new, old, &second["data"]["alreadyExists"]), (201, 200, &json!(true)), "{first} {second}");
    let names = first["data"]["files"].as_array().unwrap();
    assert!(names.contains(&json!("package.json")) && names.contains(&json!("src/own.ts")), "{first}");
    assert_eq!(first["data"]["previewUrl"], json!(format!("/preview/{PROJECT}/")));
    for name in ["index.html", "src/own.ts", ".doable/notes.md", ".git/HEAD"] {
        assert!(root.join(name).is_file(), "{name}");
    }
    assert!(!root.join(".doable/x").exists());

    let path = format!("/projects/{PROJECT}/build/stream?cursor=3");
    assert_eq!(service.request(Method::GET, &path).send().await.unwrap().status(), 401);
    assert_eq!(service.request(Method::GET, &path).bearer_auth(token("budi")).send().await.unwrap().status(), 404);
    let mut events = service.request(Method::GET, &path.replace("=3", "=start")).bearer_auth(token("cici")).send().await.unwrap();
    let mut said = String::new();
    while !said.contains("Local:") {
        said += std::str::from_utf8(&events.chunk().await.unwrap_or_else(|error| panic!("{error}: {said}")).unwrap()).unwrap();
    }
    assert!(said.contains(r#"{"type":"build_warning","data":{"message":"warning: <REDACTED:email> src/x.ts"},"seq":2,"ts":"#), "{said}");
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn previews_reach_the_server_of_their_project() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Some(service) = Service::start().await else { return };
    service.seed().await;
    let base = format!("/preview/{PROJECT}/");
    let get = async |path: &str, name: &'static str, value: &str| {
        let answer = service.request(Method::GET, path).header(name, value).send().await.unwrap();
        (answer.status().as_u16(), answer.headers().clone(), answer.text().await.unwrap())
    };
    for path in [&*base, "/preview/x/", "/src/x.ts"] {
        assert_eq!(get(path, "accept", "text/html").await.0, 404, "{path}");
    }
    let root = service.write_vite(PROJECT);
    std::fs::write(root.join("broken"), "").unwrap();
    let (status, headers, page) = get(&base, "accept", "text/html").await;
    assert_eq!((status, &headers["retry-after"]), (503, &"5".parse().unwrap()));
    assert!(page.contains("<html"));
    let (status, _, body) = get(&base, "accept", "*/*").await;
    assert_eq!((status, body.contains("dev_server_starting")), (503, true));
    let (status, why) = service.send(Method::GET, &format!("/projects/{PROJECT}/preview-url"), "ani", json!({})).await;
    let why = why["error"].as_str().unwrap();
    assert_eq!(status, 500);
    assert!(why.contains("exited with code 3 before") && why.contains("it is broken"), "{why}");
    std::fs::remove_file(root.join("broken")).unwrap();

    // Many at once start one server. It is not tried again right away.
    tokio::time::sleep(std::time::Duration::from_millis(3100)).await;
    let (first, second) = tokio::join!(get(&base, "accept", "text/html"), get(&base, "accept", "text/html"));
    assert_eq!((first.0, second.0), (200, 200));
    let (_, headers, page) = first;
    assert!(page.contains("<p>hello</p>") && page.contains("doable-project-id") && page.contains("@react-refresh"), "{page}");
    assert!(headers["content-security-policy"].to_str().unwrap().contains("frame-ancestors 'self'"));
    assert!(headers["cache-control"].to_str().unwrap().contains("no-store") && !headers.contains_key("etag"));
    let (status, headers, body) = get(&format!("{base}slow.ts?t=1"), "accept", "*/*").await;
    assert_eq!((status, &*body, &headers["content-type"]), (200, "done", &"application/javascript; charset=utf-8".parse().unwrap()));
    assert!(get(&format!("{base}node_modules/.vite/deps/a.js"), "accept", "*/*").await.2.contains("location.reload"));
    assert_eq!(get("/src/x.ts", "referer", &format!("http://a.b{base}")).await.2, "by page");
    assert_eq!(get(&format!("/preview/{PROJECT}"), "accept", "*/*").await.0, 303);

    // It sees nothing of what this program knows.
    let seen: Value = serde_json::from_str(&get(&format!("{base}env?a=%2F&b"), "accept-encoding", "gzip").await.2).unwrap();
    assert_eq!(seen["url"], format!("{base}env?a=%2F&b"));
    assert_eq!(seen["env"]["DOABLE_PROJECT_ID"], PROJECT);
    assert!(seen["env"]["TEST_DATABASE_URL"].is_null() && seen["headers"]["accept-encoding"].is_null(), "{seen}");

    let mut socket = tokio::net::TcpStream::connect(service.address()).await.unwrap();
    let hello = format!(
        "GET {base}__hmr?token=1 HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
    );
    socket.write_all(hello.as_bytes()).await.unwrap();
    let mut said = Vec::new();
    while !said.ends_with(b"\x81\x01/") {
        assert_ne!(socket.read_buf(&mut said).await.unwrap(), 0, "{}", String::from_utf8_lossy(&said));
    }
    assert!(String::from_utf8_lossy(&said).to_lowercase().contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="));

    let path = format!("{base}__doable/token");
    let ask = async |user: Option<&str>| {
        let request = service.request(Method::POST, &path);
        let request = if let Some(user) = user { request.header("cookie", format!("a=b; doable_access_token={}", token(user))) } else { request };
        let answer = request.send().await.unwrap();
        (answer.status().as_u16(), answer.json::<Value>().await.unwrap())
    };
    for (user, known) in [(None, false), (Some("ani"), true), (Some("budi"), false)] {
        let (status, body) = ask(user).await;
        assert_eq!((status, &body["expiresIn"]), (200, &json!(900)));
        let claims = service.app.as_ref().unwrap().project_tokens.read(body["token"].as_str().unwrap()).unwrap();
        assert_eq!((claims["projectId"].as_str(), claims["userId"].is_string()), (Some(PROJECT), known));
    }
    for _ in 0..7 {
        assert_eq!(ask(None).await.0, 200);
    }
    assert_eq!(ask(None).await.0, 429);

    let chat = async |path: &str, from: &str, body: Value| {
        let answer = service.request(Method::POST, path).header("referer", from).json(&body).send().await.unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    };
    assert_eq!(chat("/api/chat", "http://a.b/", json!({})).await.0, 400);
    assert_eq!(chat("/api/chat", &format!("http://a.b{base}"), json!({ "messages": [] })).await, (400, "Empty messages".into()));

    // The connection ends with the server.
    service.app.as_ref().unwrap().previews.stop_all().await;
    assert_eq!(socket.read(&mut [0; 8]).await.unwrap_or(0), 0);
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_the_ai_made_are_kept_for_a_day() {
    use std::time::{Duration, SystemTime};
    let Some(service) = Service::start().await else { return };
    let folder = &service.app.as_ref().unwrap().artifacts;
    std::fs::create_dir_all(folder).unwrap();
    let name = "f9000000-0000-4000-8000-000000000011-deck-1.html";
    for name in [name, "f9000000-0000-4000-8000-000000000011", "other.txt"] {
        std::fs::write(folder.join(name), "<p>").unwrap();
    }
    let get = async |path: &str| service.request(Method::GET, &format!("/artifacts/{path}")).send().await.unwrap();
    let answer = get(name).await;
    assert_eq!(answer.headers()["content-disposition"], "attachment; filename=\"deck-1.html\"");
    assert!(!answer.headers().contains_key("content-security-policy"));
    assert_eq!(answer.text().await.unwrap(), "<p>");
    let answer = get(&format!("{name}?inline=1")).await;
    assert!(answer.headers()["content-security-policy"].to_str().unwrap().starts_with("sandbox allow-scripts"));
    for other in ["other.txt", "f9000000-0000-4000-8000-000000000011", "..%2Fother.txt", "f9000000-0000-4000-8000-000000000011-..%2Fa"] {
        assert_eq!(get(other).await.status(), 404, "{other}");
    }
    rigo_api::routes::artifacts::forget(folder).await.unwrap();
    assert_eq!(get(name).await.status(), 200);
    for name in [name, "other.txt"] {
        let file = std::fs::File::options().write(true).open(folder.join(name)).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(25 * 60 * 60)).unwrap();
    }
    rigo_api::routes::artifacts::forget(folder).await.unwrap();
    assert_eq!(get(name).await.status(), 404);
    assert!(folder.join("other.txt").exists());
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn conversations_are_read_in_pages() {
    let Some(service) = Service::start().await else { return };
    service.seed().await;
    // Several at the same time, as when they were imported.
    const FILL: &str = "
        INSERT INTO ai_messages (session_id, role, content, created_at)
        SELECT id, 'user', n::text, timestamptz '2030-01-01' + interval '1 microsecond' * (n / 3)
        FROM ai_sessions, generate_series(1, 25) n WHERE project_id = $1";
    service.db.all(FILL, rigo_api::params![PROJECT]).await.unwrap();
    let chat = format!("/projects/{PROJECT}/chat");
    let mut seen = std::collections::HashSet::new();
    let mut before = String::new();
    loop {
        let (status, page) = service.send(Method::GET, &format!("{chat}/history?limit=4{before}"), "cici", json!({})).await;
        assert_eq!(status, 200, "{page}");
        let messages = page["data"].as_array().unwrap();
        assert!(messages.iter().all(|message| seen.insert(message["id"].to_string())), "{page}");
        if page["hasMore"] == false {
            break;
        }
        assert_eq!(messages.len(), 4);
        before = format!("&before={}", messages[0]["id"].as_str().unwrap());
    }
    assert_eq!(seen.len(), 27);

    let queue = format!("{chat}/queue");
    for _ in 0..rigo_api::limits::MAX_QUEUE {
        assert_eq!(service.send(Method::POST, &queue, "ani", json!({ "content": "next" })).await.0, 200);
    }
    assert_eq!(service.send(Method::POST, &queue, "ani", json!({ "content": "next" })).await.0, 429);

    assert_eq!(service.send(Method::DELETE, &chat, "ani", json!({})).await.0, 200);
    let left = service.send(Method::GET, &format!("{chat}/history"), "ani", json!({})).await.1;
    assert_eq!(left, json!({ "data": [], "hasMore": false }));
    const KNOWN: &str = "SELECT copilot_session_id FROM ai_sessions WHERE project_id = $1";
    let session = service.db.one(KNOWN, rigo_api::params![PROJECT]).await.unwrap().unwrap();
    assert!(session["copilot_session_id"].is_null());
    service.stop().await;
}

/// Uses a service of the shop for someone.
async fn act(service: &Service, user: Option<char>, name: &str, action: &str, props: Value) -> Value {
    let app = service.app.as_ref().unwrap();
    let user = user.map(|last| format!("00000000-0000-4000-8000-00000000000{last}").parse().unwrap());
    let (workspace, project) = ("10000000-0000-4000-8000-000000000001", Some(PROJECT.parse().unwrap()));
    let asked = rigo_api::actions::Asked { service: name, action, props: &props, user, workspace, project };
    rigo_api::actions::run(app, &asked, std::time::Duration::from_secs(5)).await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_code_of_services_gets_what_it_needs_and_no_more() {
    use axum::{Router, routing::post};
    let Some(service) = seeded().await else { return };
    let app = service.app.clone().unwrap();
    let act = async |user, action: &str, props| act(&service, user, "openai", action, props).await;

    // What it keeps is of a user, or of the workspace.
    for (user, scope, count) in [('a', "FLOW", 1), ('a', "FLOW", 2), ('c', "FLOW", 1), ('a', "PROJECT", 1), ('c', "PROJECT", 2)] {
        let kept = act(Some(user), "keep", json!({ "scope": scope })).await;
        assert_eq!(kept["output"], count, "{kept}");
    }
    assert_eq!(act(Some('a'), "forget", json!({})).await["output"], Value::Null);
    assert_eq!(act(Some('a'), "keep", json!({ "scope": "FLOW" })).await["output"], 1);
    assert_eq!(act(None, "keep", json!({ "scope": "FLOW" })).await["success"], false);
    let made = act(Some('a'), "generateImage", json!({})).await["output"].as_str().unwrap().to_owned();
    let made = made.strip_prefix("http://api.example").unwrap();
    assert_eq!(service.request(Method::GET, made).send().await.unwrap().text().await.unwrap(), "picture");
    let other = act(Some('a'), "other_service", json!({ "name": "openai" })).await;
    assert_eq!(other["output"], json!({ "apiKey": "k" }));
    let missing = act(Some('a'), "nothing", json!({})).await;
    assert!(missing["error"].as_str().unwrap().starts_with("Action 'nothing' not found in openai. Available: ask, "), "{missing}");
    assert_eq!(act(Some('a'), "other", json!({})).await["output"], "1");

    // It sees neither files nor secrets of this server, and starts nothing.
    let looked = act(Some('a'), "look", json!({ "file": "/etc/passwd" })).await["output"].take();
    assert_eq!((&looked["read"], &looked["run"]), (&json!("ERR_ACCESS_DENIED"), &json!("ERR_ACCESS_DENIED")), "{looked}");
    let names = looked["names"].to_string();
    assert!(!names.contains("DATABASE") && !names.contains("CARGO"), "{names}");

    // Admins see what it asked for, without what is secret in it.
    let stub = Router::new().route("/x", post(|body: String| async move { body }));
    let url = format!("http://{}/x", common::listen("127.0.0.1:0", stub).await);
    let done = act(Some('a'), "request", json!({ "url": url, "body": "{\"a\":1,\"password\":\"hidden\"}" })).await;
    let _ = done["output"].as_object().unwrap_or_else(|| panic!("{done}"));
    assert_eq!(done["httpTraces"].as_array().map(Vec::len), Some(1), "{done}");
    let (_, history) = service.send(Method::GET, "/xray/history/openai?limit=1", "dodi", Value::Null).await;
    assert_eq!((&history["data"][0]["httpCalls"][0]["method"], &history["data"][0]["status"]), (&json!("POST"), &json!("success")), "{history}");
    assert!(!done["httpTraces"].to_string().contains("hidden") && !history.to_string().contains("hidden"), "{history}");
    let (_, stats) = service.send(Method::GET, "/xray/stats/openai", "dodi", Value::Null).await;
    assert_eq!(stats["data"]["errorCount"], 2, "{stats}");
    let id = history["data"][0]["id"].as_str().unwrap();
    assert_eq!(service.send(Method::GET, &format!("/xray/call/{id}"), "dodi", Value::Null).await.0, 200);
    assert_eq!(service.send(Method::GET, "/xray/call/x", "dodi", Value::Null).await.0, 404);

    // One that never ends does not stop others, also if it keeps the program busy, or ends it.
    let (never, busy, exit) =
        (act(Some('a'), "never", json!({})), act(Some('a'), "busy", json!({})), async { act(Some('a'), "exit", json!({})).await });
    let never = never.await;
    assert_eq!((&never["success"], &never["error"]), (&json!(false), &json!("It took too long")));
    assert_eq!(act(Some('a'), "ask_chatgpt", json!({})).await["output"]["answer"], 42);
    assert_eq!(busy.await["success"], false);
    assert_eq!(act(Some('a'), "ask_chatgpt", json!({})).await["output"]["answer"], 42);
    assert_eq!(exit.await["error"], "The services stopped");
    assert_eq!(act(Some('a'), "ask_chatgpt", json!({})).await["output"]["answer"], 42);
    assert_eq!(service.send(Method::GET, "/xray/active", "dodi", Value::Null).await.1["data"], json!([]));

    let log = "SELECT count(*)::int AS all, count(*) FILTER (WHERE NOT success)::int AS bad FROM integration_usage_log
        WHERE integration_id = 'openai'";
    let log = service.db.one(log, &[]).await.unwrap().unwrap();
    assert_eq!((&log["all"], &log["bad"]), (&json!(19), &json!(4)));

    // It tries keys, but may not look around in this network with them, by whatever name.
    assert_eq!(app.actions.check("openai", &json!({ "apiKey": url })).await, Some((true, None)));
    let folder = tempfile::tempdir().unwrap();
    let public = rigo_api::actions::Actions::new(common::services(folder.path()), false, String::new());
    let port = url.rsplit_once(':').unwrap().1;
    for host in ["127.0.0.1", "localhost", "[::1]", "[::ffff:127.0.0.1]", "2130706433", "0.0.0.0"] {
        let (valid, why) = public.check("openai", &json!({ "apiKey": format!("http://{host}:{port}") })).await.unwrap();
        assert!(!valid && why.as_ref().unwrap().contains("private network"), "{host}: {why:?}");
    }
    assert!(public.runner.is_running().await);
    public.runner.stop().await;
    assert!(!public.runner.is_running().await);
    drop(app);
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn access_to_services_is_renewed_and_some_actions_are_ours() {
    use axum::{Form, Json, Router, body::Bytes, extract::Query, http::HeaderMap, routing::{get, post}};
    use std::{collections::HashMap, sync::{Arc, atomic::{AtomicUsize, Ordering::Relaxed}}};
    let renewed = Arc::new(AtomicUsize::new(0));
    let count = renewed.clone();
    let renew = move |Form(asked): Form<HashMap<String, String>>| async move {
        assert_eq!((&*asked["grant_type"], &*asked["refresh_token"]), ("refresh_token", "r1"));
        count.fetch_add(1, Relaxed);
        Json(json!({ "ok": true, "access_token": "t2", "expires_in": 3600 }))
    };
    let speak = |headers: HeaderMap, Query(asked): Query<HashMap<String, String>>, Json(body): Json<Value>| async move {
        assert_eq!((&headers["xi-api-key"], &*asked["output_format"]), (&"key".parse::<axum::http::HeaderValue>().unwrap(), "mp3_44100_128"));
        body["text"].as_str().unwrap().to_owned()
    };
    let listen = |body: Bytes| async move {
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("scribe_v1") && body.contains("recording.wav") && body.contains("sound"), "{body}");
        Json(json!({ "text": "[noise]", "words": [{ "text": "Hi" }, { "type": "spacing", "text": " " }, { "text": "you" }] }))
    };
    let stub = Router::new()
        .route("/slack.com/api/oauth.v2.access", post(renew))
        .route("/api.eu.elevenlabs.io/v1/text-to-speech/{voice}", post(speak))
        .route("/api.eu.elevenlabs.io/v1/speech-to-text", post(listen))
        .route("/base.example/rest/v1/rpc/exec_sql", post(|Json(asked): Json<Value>| async move { Json(asked) }))
        .route("/", get(|| async { "" }));
    let url = format!("http://{}", common::listen("127.0.0.1:0", stub).await);
    let Some(service) = Service::with_github(&url).await else { return };
    service.seed().await;
    let connect = async |name: &str, kind: &str, scope: &str, access: Value| {
        const QUERY: &str = "
            INSERT INTO integration_connections (workspace_id, user_id, integration_id, scope, project_id, auth_type, credentials_encrypted, status)
            VALUES ('10000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-00000000000a', $1, $2::text,
              CASE WHEN $2::text = 'project' THEN $5::uuid END, $3, pgp_sym_encrypt($4, 'doable-dev-encryption-key'), 'active')";
        service.db.all(QUERY, rigo_api::params![name, scope, kind, access.to_string(), PROJECT]).await.unwrap();
    };
    let old = json!({ "access_token": "t1", "refresh_token": "r1", "claimed_at": 1000, "expires_in": 3600, "client_id": "c",
        "client_secret": "s", "data": { "access_token": "t1", "team": "x" } });
    connect("slack", "oauth2", "project", old).await;
    // Two at once renew it once, and later ones use what was saved.
    let ask = || act(&service, Some('c'), "slack", "ask", json!({}));
    let (one, two) = tokio::join!(ask(), ask());
    for done in [one, two, ask().await] {
        assert_eq!((&done["output"]["auth"]["access_token"], &done["output"]["auth"]["team"]), (&json!("t2"), &json!("x")), "{done}");
    }
    assert_eq!(renewed.load(Relaxed), 1);
    // That of a user comes first, and is only for them.
    connect("slack", "oauth2", "user", json!({ "access_token": "own" })).await;
    let mine = act(&service, Some('a'), "slack", "ask", json!({})).await;
    assert_eq!(mine["output"]["auth"]["access_token"], "own");
    assert_eq!(ask().await["output"]["auth"]["access_token"], "t2");
    assert_eq!(act(&service, None, "slack", "ask", json!({})).await["output"]["auth"]["access_token"], "t2");

    connect("elevenlabs", "custom_auth", "workspace", json!({ "apiKey": "key", "region": "eu" })).await;
    let speak = |voice: &str| json!({ "text": "Hello", "voice": voice });
    let sound = act(&service, Some('a'), "elevenlabs", "tts", speak("v1")).await;
    let path = sound["output"].as_str().unwrap_or_else(|| panic!("{sound}")).strip_prefix("http://api.example").unwrap().to_owned();
    assert!(path.ends_with(".mp3"));
    assert_eq!(service.request(Method::GET, &path).send().await.unwrap().text().await.unwrap(), "Hello");
    assert_eq!(act(&service, Some('a'), "elevenlabs", "tts", speak("../v1")).await["success"], false);
    let recording = json!({ "audioBase64": "c291bmQ=", "mimeType": "audio/wav;codecs=1" });
    assert_eq!(act(&service, Some('a'), "elevenlabs", "transcribe", recording).await["output"], "Hi you");

    connect("supabase", "custom_auth", "workspace", json!({ "url": "https://base.example/", "apiKey": "key" })).await;
    let done = act(&service, Some('a'), "supabase", "execute_sql", json!({ "sql": "SELECT 1" })).await;
    assert_eq!(done["output"], json!({ "query": "SELECT 1" }), "{done}");
    service.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_are_written_down_as_admins_want() {
    use rigo_api::spans;
    let Some(service) = seeded().await else { return };
    let app = service.app.clone().unwrap();
    tokio::spawn(spans::work(app.clone()));
    let path = format!("/projects/{PROJECT}");
    let count = async || service.db.one("SELECT count(*)::int AS count FROM traces WHERE root_span_name LIKE '%{project}'", &[]).await
        .unwrap().unwrap()["count"].as_i64().unwrap();
    let ask = async |user: &str| service.send(Method::GET, &path, user, Value::Null).await.0;
    let wait = async |least: i64| {
        for _ in 0..100 {
            if count().await >= least {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("there are only {}", count().await);
    };
    let before = count().await;
    assert_eq!(ask("ani").await, 200);
    // For one user, and at once.
    let wanted = json!({ "scope": "user", "scope_value": "00000000-0000-4000-8000-00000000000c", "level": "full", "reason": "to see", "ttl_min": 5 });
    let (status, added) = service.send(Method::POST, "/admin/tracing/overrides", "dodi", wanted).await;
    assert!(status < 300, "{added}");
    assert_eq!((ask("ani").await, ask("cici").await), (200, 200));
    wait(before + 1).await;
    const LAST: &str = "
        SELECT t.user_id, t.project_id, t.status, s.attributes, s.name FROM traces t JOIN spans s USING (trace_id)
        WHERE root_span_name LIKE '%{project}' ORDER BY t.started_at DESC LIMIT 1";
    let last = service.db.one(LAST, &[]).await.unwrap().unwrap();
    assert_eq!((&last["user_id"], &last["project_id"]), (&json!("00000000-0000-4000-8000-00000000000c"), &json!(PROJECT)));
    assert_eq!((&last["attributes"]["http.status_code"], &last["status"]), (&json!(200), &json!("ok")), "{last}");
    // For everybody.
    let (status, set) = service.send(Method::POST, "/admin/tracing/level", "dodi", json!({ "level": "full", "reason": "to see" })).await;
    assert_eq!(status, 200, "{set}");
    ask("ani").await;
    wait(before + 2).await;
    assert_eq!(service.send(Method::GET, "/admin/tracing/level", "dodi", Value::Null).await.1["level"], "full");
    let wrong = json!({ "scope": "route", "scope_value": "(", "level": "off", "reason": "to see", "ttl_min": 5 });
    assert_eq!(service.send(Method::POST, "/admin/tracing/overrides", "dodi", wrong).await.0, 400);

    service.db.all("UPDATE traces SET started_at = now() - interval '40 days'", &[]).await.unwrap();
    spans::forget_old(&app).await.unwrap();
    assert!(count().await <= 1);
    drop(app);
    service.stop().await;
}

#[tokio::test]
async fn a_key_in_the_environment_is_for_the_setup() {
    let Some(service) = Service::start().await else { return };
    let app = service.app.clone().unwrap();
    let saved = async || service.db.all("SELECT key, value FROM platform_config WHERE key LIKE 'setup.ai%' ORDER BY key", &[]).await.unwrap();
    rigo_api::preset::provider(&app, |_| None).await.unwrap_or_else(|_| panic!());
    assert!(saved().await.is_empty());
    let env = |name: &str| (name == "GEMINI_API_KEY").then(|| "secret-key".to_owned());
    rigo_api::preset::provider(&app, env).await.unwrap_or_else(|_| panic!());
    let first = saved().await;
    assert_eq!(first.len(), 4);
    assert!(!json!(first).to_string().contains("secret-key"));
    assert_eq!(app.vault.unseal(first[3]["value"].as_str().unwrap()).unwrap_or_else(|_| panic!()), "secret-key");
    // It never takes the place of another one.
    let other = |name: &str| (name == "OPENAI_API_KEY").then(|| "other".to_owned());
    rigo_api::preset::provider(&app, other).await.unwrap_or_else(|_| panic!());
    assert_eq!(saved().await, first);
    let models = service.db.all("SELECT DISTINCT provider_model AS model FROM platform_ai_defaults", &[]).await.unwrap();
    assert!(models.contains(&json!({ "model": "gemini-2.5-pro" })), "{models:?}");
    drop(app);
    service.stop().await;
}
