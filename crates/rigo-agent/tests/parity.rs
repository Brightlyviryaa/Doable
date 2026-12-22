//! Compares this crate with what the TypeScript code decided, recorded in
//! `expected.json` before that code was removed.

use std::{path::Path, sync::Arc};

use parking_lot::Mutex;
use rigo_agent::{AuditSink, Policy, PolicyStore, Sandbox, guard};
use serde_json::{Map, Value, json};

fn expected() -> Value {
    serde_json::from_str(include_str!("expected.json")).unwrap()
}

fn object(value: &Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

/// The defaults with some keys replaced, as `setGlobal` does.
fn global(changes: &Value) -> Policy {
    let mut policy = object(&serde_json::to_value(Policy::default()).unwrap());
    policy.extend(object(changes));
    serde_json::from_value(policy.into()).unwrap()
}

#[test]
fn defaults_are_the_same() {
    let expected = &expected()["defaults"];
    for (key, value) in object(&serde_json::to_value(Policy::default()).unwrap()) {
        assert_eq!(value, expected[&key], "{key}");
    }
}

#[test]
fn permissions_are_decided_alike() {
    let expected = expected();
    let root = Path::new(expected["root"].as_str().unwrap());
    let requests = expected["requests"].as_array().unwrap();
    for case in expected["sandbox"].as_array().unwrap() {
        let store = Arc::new(PolicyStore::new(global(&case["global"])).unwrap());
        store.set_user("u1", object(&case["user"])).unwrap();
        for (request, wanted) in requests.iter().zip(case["results"].as_array().unwrap()) {
            let audit = Arc::new(Mutex::new(Vec::new()));
            let sink: AuditSink = {
                let audit = audit.clone();
                Arc::new(move |entry| audit.lock().push(entry))
            };
            let sandbox = Sandbox::new("u1", root, store.clone(), Some(sink));
            let decision = sandbox.check(request);
            let audit = audit.lock();
            let mut actual = json!({
                "approved": decision.is_ok(),
                "audited": audit.len(),
            });
            if let Err(denial) = decision {
                actual["feedback"] = denial.feedback.into();
            }
            if let Some(entry) = audit.first() {
                actual["kind"] = entry.kind.clone().into();
                if let Some(reason) = &entry.reason {
                    actual["reason"] = reason.clone().into();
                }
            }
            assert_eq!(
                &actual, wanted,
                "{request} with {} and {}",
                case["global"], case["user"]
            );
        }
    }
}

#[test]
fn rate_limits_apply_alike() {
    let expected = expected();
    let root = Path::new(expected["root"].as_str().unwrap());
    let store = PolicyStore::new(Policy {
        commands_per_minute: 3,
        writes_per_minute: 2,
        ..Policy::default()
    });
    let sandbox = Sandbox::new("u1", root, Arc::new(store.unwrap()), None);
    for case in expected["limited"].as_array().unwrap() {
        let feedback = sandbox.check(&case["request"]).err().map(|d| d.feedback);
        assert_eq!(json!(feedback), case["feedback"], "{}", case["request"]);
    }
}

#[test]
fn tool_calls_are_checked_alike() {
    let expected = expected();
    let root = expected["root"].as_str().unwrap();
    for case in expected["hooks"].as_array().unwrap() {
        let tool = case["toolName"].as_str().unwrap();
        let args = &case["toolArgs"];
        let rewritten = guard::rewrite_args(tool, args, &format!("{root}/"));
        let refusal = guard::refusal(
            tool,
            rewritten.as_ref().unwrap_or(args),
            case["mode"] == "plan",
            case["appDb"] == true,
        );
        // A refused call is not rewritten.
        let rewritten = rewritten.filter(|_| refusal.is_none());
        assert_eq!(json!(refusal), case["denied"], "{case}");
        assert_eq!(json!(rewritten), case["modifiedArgs"], "{case}");
    }
}
