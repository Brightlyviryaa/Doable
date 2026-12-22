//! What the original did not do, or did wrong. Needs `TEST_DATABASE_URL`, see
//! `parity.rs`.

mod common;

use common::{Service, token};
use reqwest::Method;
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
