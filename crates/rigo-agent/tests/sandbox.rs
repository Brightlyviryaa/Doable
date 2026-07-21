//! What the TypeScript version did not check.

use std::{fs, os::unix::fs::symlink, path::PathBuf, sync::Arc};

use rigo_agent::{Policy, PolicyStore, Sandbox};
use serde_json::{Value, json};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rigo-agent-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("project/src")).unwrap();
        fs::create_dir_all(dir.join("shared")).unwrap();
        fs::write(dir.join("secret"), "x").unwrap();
        Self(dir)
    }

    fn path(&self, path: &str) -> String {
        self.0.join(path).to_str().unwrap().into()
    }

    fn sandbox(&self, policy: Policy) -> Sandbox {
        let policies = Arc::new(PolicyStore::new(policy).unwrap());
        Sandbox::new("u1", &self.0.join("project"), policies, None)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(path: &str) -> Value {
    json!({ "kind": "write", "fileName": path })
}

fn read(path: &str) -> Value {
    json!({ "kind": "read", "path": path })
}

#[test]
fn links_cannot_lead_out_of_the_project() {
    let dir = Dir::new("links");
    symlink(&dir.0, dir.path("project/up")).unwrap();
    symlink(dir.path("secret"), dir.path("project/file")).unwrap();
    symlink(dir.path("missing"), dir.path("project/dangling")).unwrap();
    symlink(dir.path("project/src"), dir.path("project/inner")).unwrap();
    let sandbox = dir.sandbox(Policy::default());
    for path in ["up/secret", "up/new/file", "file", "dangling", "inner/../../secret"] {
        let path = dir.path(&format!("project/{path}"));
        assert!(sandbox.check(&write(&path)).is_err(), "{path}");
        assert!(sandbox.check(&read(&path)).is_err(), "{path}");
        let shell = json!({
            "kind": "shell", "fullCommandText": "cat x",
            "commands": [{ "identifier": "cat" }], "possiblePaths": [path],
        });
        assert!(sandbox.check(&shell).is_err(), "{path}");
    }
    for path in ["src/new/file", "inner/a.ts", "new", "src/../a.ts"] {
        let path = dir.path(&format!("project/{path}"));
        assert_eq!(sandbox.check(&write(&path)), Ok(()), "{path}");
    }
}

#[test]
fn the_real_name_of_the_project_is_inside_too() {
    let dir = Dir::new("real");
    let real = dir.0.canonicalize().unwrap().join("project/src/a.ts");
    let mut request = write(&dir.path("project/src/a.ts"));
    request["resolvedPath"] = json!(real);
    assert_eq!(dir.sandbox(Policy::default()).check(&request), Ok(()));
    request["resolvedPath"] = json!(dir.path("secret"));
    assert!(dir.sandbox(Policy::default()).check(&request).is_err());
}

#[test]
fn shared_packages_are_read_only() {
    let dir = Dir::new("shared");
    fs::write(dir.path("shared/index.js"), "").unwrap();
    symlink(dir.path("shared"), dir.path("project/linked")).unwrap();
    let path = dir.path("project/linked/index.js");
    assert!(dir.sandbox(Policy::default()).check(&read(&path)).is_err());
    let sandbox = dir.sandbox(Policy {
        read_only_roots: vec![dir.path("shared")],
        ..Policy::default()
    });
    assert_eq!(sandbox.check(&read(&path)), Ok(()));
    assert_eq!(sandbox.check(&read(&dir.path("shared/index.js"))), Ok(()));
    assert!(sandbox.check(&write(&path)).is_err());
}

#[test]
fn every_file_of_a_write_is_checked() {
    let dir = Dir::new("edits");
    let sandbox = dir.sandbox(Policy {
        max_write_bytes: 4,
        ..Policy::default()
    });
    let mut request = write(&dir.path("project/a.ts"));
    request["fileEdits"] = json!([{ "after": { "path": dir.path("project/b.ts"), "content": "1234" } }]);
    assert_eq!(sandbox.check(&request), Ok(()));
    request["fileEdits"][0]["after"]["content"] = json!("12345");
    assert_eq!(sandbox.check(&request).unwrap_err().reason, "file too large");
    request["fileEdits"][0]["after"] = Value::Null;
    request["fileEdits"][0]["before"] = json!({ "path": dir.path("secret"), "content": "x" });
    assert_eq!(sandbox.check(&request).unwrap_err().reason, "outside sandbox");
}

#[test]
fn unclear_requests_are_refused() {
    let dir = Dir::new("unclear");
    let sandbox = dir.sandbox(Policy::default());
    let shell = json!({ "kind": "shell", "fullCommandText": "\u{0}", "commands": [] });
    assert!(sandbox.check(&shell).is_err());
    let mut bypass = write(&dir.path("project/a.ts"));
    bypass["requestSandboxBypass"] = json!(true);
    assert!(sandbox.check(&bypass).is_err());
    assert!(sandbox.check(&Value::Null).is_err());
}

#[test]
fn a_bad_policy_changes_nothing() {
    let store = PolicyStore::new(Policy::default()).unwrap();
    let object = |value: Value| value.as_object().unwrap().clone();
    let good = object(json!({ "sandbox.commands.allowed": { "mode": "extend", "add": ["make"] } }));
    store.set_user("u1", good).unwrap();
    for bad in [
        json!({ "sandbox.urls.denylist": ["("] }),
        json!({ "sandbox.typo": true }),
        json!({ "sandbox.commands.blockAll": "yes" }),
        json!({ "sandbox.commands.allowed": { "mode": "extend", "ad": [] } }),
        json!({ "sandbox.rateLimit.writesPerMinute": 1_000_000 }),
    ] {
        assert!(store.set_user("u1", object(bad.clone())).is_err(), "{bad}");
    }
    let broken = Policy {
        traversal_patterns: vec!["(".into()],
        ..Policy::default()
    };
    assert!(store.set_global(broken).is_err());
    assert!(store.rules("u1").policy.commands_allowed.contains(&"make".into()));

    // A change for everyone reaches users with overrides of their own.
    let global = Policy {
        commands_allowed: vec!["ls".into()],
        suspended: true,
        ..Policy::default()
    };
    store.set_global(global).unwrap();
    assert_eq!(store.rules("u1").policy.commands_allowed, ["ls", "make"]);
    assert!(store.rules("u1").policy.suspended);
    store.set_user("u1", Default::default()).unwrap();
    assert_eq!(store.rules("u1").policy.commands_allowed, ["ls"]);
}
