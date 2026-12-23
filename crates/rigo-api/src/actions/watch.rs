//! What services are doing and did not long ago, for admins who look why
//! something is slow or fails. It is forgotten when this program ends.

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use chrono::Utc;
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::{
    limits::{MAX_WATCHED, MAX_WATCHED_HTTP, MAX_WATCHED_SLOW, MAX_WATCHED_TIMES},
    redact,
};

/// The parts of one use, or the requests that a service made.
#[derive(Default)]
struct Stats {
    good: u64,
    bad: u64,
    times: VecDeque<i64>,
    slow_http: Vec<Value>,
    slow_phases: Vec<Value>,
    last: i64,
    last_error: Value,
    last_error_at: Value,
}

#[derive(Default)]
struct State {
    asked: u64,
    active: HashMap<u64, Value>,
    ended: VecDeque<Arc<Value>>,
    /// For each service that was used. There are as many as in the list.
    stats: HashMap<String, Stats>,
}

#[derive(Default)]
pub struct Watch(Mutex<State>);

fn now() -> i64 {
    Utc::now().timestamp_millis()
}

fn end_phase(call: &mut Value, now: i64) {
    let last = call["phases"].as_array_mut().and_then(|phases| phases.last_mut());
    if let Some(phase) = last.filter(|phase| phase["endedAt"].is_null()) {
        phase["endedAt"] = now.into();
        phase["durationMs"] = (now - phase["startedAt"].as_i64().unwrap_or(now)).into();
    }
}

/// Text of a request, without most of what is secret in it.
fn short(text: &Value, most: usize) -> Value {
    let Some(text) = text.as_str() else { return Value::Null };
    let text = match serde_json::from_str(text) {
        Ok(known) => redact::json(known).to_string(),
        Err(_) => redact::text(text),
    };
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}... [cut]", &text[..end]).into(),
        None => text.into(),
    }
}

fn headers(given: &Value) -> Value {
    let given = given.as_object().into_iter().flatten();
    // Services have many names for keys, and hardly any other header helps.
    let known = ["content-type", "content-length", "accept", "user-agent", "date", "retry-after", "x-request-id"];
    given.map(|(name, value)| (name.clone(), if known.contains(&&*name.to_lowercase()) { value.clone() } else { "[REDACTED]".into() })).collect()
}

/// Of a list of the slowest, with one more.
fn slowest(list: &mut Vec<Value>, new: Value) {
    let took = |one: &Value| one["durationMs"].as_i64().unwrap_or_default();
    let at = list.partition_point(|one| took(one) >= took(&new));
    list.insert(at, new);
    list.truncate(MAX_WATCHED_SLOW);
}

impl Watch {
    pub fn start(self: &Arc<Self>, service: &str, action: &str, project: Option<String>, user: Option<String>) -> Watched {
        let mut state = self.0.lock();
        state.asked += 1;
        let (id, now) = (state.asked, now());
        let call = json!({
            "id": format!("xray-{id}-{now}"), "kind": "integration", "integrationId": service, "actionName": action,
            "projectId": project, "userId": user, "startedAt": now, "endedAt": null, "durationMs": null,
            "status": "running", "error": null, "phases": [], "httpCalls": [], "currentPhase": null,
        });
        state.active.insert(id, call);
        Watched { watch: self.clone(), id, traces: Vec::new(), ended: false }
    }

    /// Those that run, the longest first, and only if for so long.
    pub fn active(&self, least: i64) -> Value {
        let now = now();
        let since = |at: &Value| now - at.as_i64().unwrap_or(now);
        let state = self.0.lock();
        let mut found: Vec<Value> = state
            .active
            .values()
            .filter(|call| since(&call["startedAt"]) >= least)
            .map(|call| {
                let all = |name: &str| call[name].as_array().map(Vec::as_slice).unwrap_or_default();
                let phases = all("phases").iter().map(|phase| {
                    let took = if phase["endedAt"].is_null() { since(&phase["startedAt"]).into() } else { phase["durationMs"].clone() };
                    json!({ "name": phase["name"], "durationMs": took })
                });
                let http = all("httpCalls").iter().rfind(|http| http["endedAt"].is_null()).map(|http| {
                    json!({ "method": http["method"], "url": http["url"], "runningMs": since(&http["startedAt"]) })
                });
                let phase = all("phases").last().filter(|phase| phase["endedAt"].is_null());
                json!({
                    "id": call["id"], "kind": call["kind"], "integrationId": call["integrationId"],
                    "actionName": call["actionName"], "projectId": call["projectId"], "runningForMs": since(&call["startedAt"]),
                    "currentPhase": call["currentPhase"], "currentPhaseRunningMs": phase.map(|phase| since(&phase["startedAt"])),
                    "httpCallCount": all("httpCalls").len(), "activeHttp": http, "phases": phases.collect::<Vec<_>>(),
                })
            })
            .collect();
        found.sort_by_key(|call| -call["runningForMs"].as_i64().unwrap_or_default());
        found.into()
    }

    pub fn stats(&self, service: &str) -> Value {
        self.0.lock().stats.get(service).map_or(Value::Null, |stats| stats.show(service))
    }

    pub fn all_stats(&self) -> Value {
        let mut all: Vec<_> = self.0.lock().stats.iter().map(|(service, stats)| stats.show(service)).collect();
        all.sort_by_key(|stats| std::cmp::Reverse(stats["totalCalls"].as_u64()));
        all.into()
    }

    /// The last ones of a service.
    pub fn history(&self, service: &str, most: usize) -> Value {
        let state = self.0.lock();
        let mut found: Vec<_> =
            state.ended.iter().rev().filter(|call| call["integrationId"] == service).take(most).cloned().collect();
        drop(state);
        found.reverse();
        found.iter().map(|call| (**call).clone()).collect()
    }

    pub fn call(&self, id: &str) -> Value {
        let state = self.0.lock();
        let active = state.active.values().find(|call| call["id"] == id).cloned();
        active.or_else(|| state.ended.iter().find(|call| call["id"] == id).map(|call| (**call).clone())).unwrap_or_default()
    }
}

impl Stats {
    fn add(&mut self, call: &Value) {
        let action = &call["actionName"];
        self.last = call["endedAt"].as_i64().unwrap_or_default();
        if call["status"] == "success" {
            self.good += 1;
        } else {
            self.bad += 1;
            (self.last_error, self.last_error_at) = (call["error"].clone(), call["endedAt"].clone());
        }
        self.times.push_back(call["durationMs"].as_i64().unwrap_or_default());
        if self.times.len() > MAX_WATCHED_TIMES {
            self.times.pop_front();
        }
        for http in call["httpCalls"].as_array().into_iter().flatten().filter(|http| !http["durationMs"].is_null()) {
            slowest(&mut self.slow_http, json!({
                "url": http["url"], "method": http["method"], "durationMs": http["durationMs"],
                "statusCode": http["statusCode"], "actionName": action, "ts": http["startedAt"],
            }));
        }
        for phase in call["phases"].as_array().into_iter().flatten() {
            slowest(&mut self.slow_phases, json!({
                "phase": phase["name"], "durationMs": phase["durationMs"], "actionName": action, "ts": phase["startedAt"],
            }));
        }
    }

    fn show(&self, service: &str) -> Value {
        let mut times: Vec<_> = self.times.iter().copied().collect();
        times.sort_unstable();
        let part = |percent: usize| times.get((times.len() * percent / 100).min(times.len().saturating_sub(1))).copied().unwrap_or(0);
        let sum: i64 = times.iter().sum();
        let count = i64::try_from(times.len()).unwrap_or(1).max(1);
        json!({
            "integrationId": service, "totalCalls": self.good + self.bad, "successCount": self.good, "errorCount": self.bad,
            "avgMs": (sum + count / 2) / count, "p50Ms": part(50), "p95Ms": part(95), "p99Ms": part(99), "maxMs": part(100),
            "slowestHttp": self.slow_http, "slowestPhases": self.slow_phases, "lastCallAt": self.last,
            "lastError": self.last_error, "lastErrorAt": self.last_error_at,
        })
    }
}

/// One use of a service, until it ends.
pub struct Watched {
    watch: Arc<Watch>,
    id: u64,
    /// The requests that were answered, for who asked.
    pub traces: Vec<Value>,
    ended: bool,
}

impl Watched {
    fn change(&self, change: impl FnOnce(&mut Value)) {
        if let Some(call) = self.watch.0.lock().active.get_mut(&self.id) {
            change(call);
        }
    }

    pub fn phase(&self, name: &str) {
        let now = now();
        self.change(|call| {
            end_phase(call, now);
            if let Some(phases) = call["phases"].as_array_mut() {
                phases.push(json!({ "name": name, "startedAt": now, "endedAt": null, "durationMs": null }));
            }
            call["currentPhase"] = name.into();
        });
    }

    /// A request started or ended. Both have the same number.
    pub fn http(&mut self, said: &Value) {
        let now = now();
        let mut done = None;
        self.change(|call| {
            let phase = call["currentPhase"].clone();
            let Some(all) = call["httpCalls"].as_array_mut() else { return };
            if said["url"].is_string() {
                if all.len() < MAX_WATCHED_HTTP {
                    // What is asked for can be secret.
                    let url = said["url"].as_str().unwrap_or_default();
                    let url = redact::text(url.split(['?', '#']).next().unwrap_or_default());
                    all.push(json!({
                        "seq": said["seq"], "method": said["method"], "url": url, "phase": phase, "startedAt": now,
                        "endedAt": null, "durationMs": null, "statusCode": null, "error": null,
                        "requestBody": short(&said["requestBody"], 2048), "responseBody": null,
                        "requestHeaders": headers(&said["requestHeaders"]),
                    }));
                }
                return;
            }
            let Some(http) = all.iter_mut().find(|http| http["seq"] == said["seq"]) else { return };
            http["endedAt"] = now.into();
            for name in ["durationMs", "statusCode"] {
                http[name] = said[name].clone();
            }
            http["error"] = short(&said["error"], 500);
            http["responseBody"] = short(&said["responseBody"], 2048);
            let mut trace = json!({ "responseHeaders": headers(&said["responseHeaders"]) });
            for name in ["url", "method", "requestHeaders", "requestBody", "statusCode", "durationMs", "responseBody"] {
                trace[name] = http[name].clone();
            }
            if !http["error"].is_null() {
                trace["error"] = http["error"].clone();
            }
            done = Some(trace);
        });
        self.traces.extend(done);
    }

    pub fn end(mut self, error: Option<&str>) -> Vec<Value> {
        self.finish(error);
        std::mem::take(&mut self.traces)
    }

    fn finish(&mut self, error: Option<&str>) {
        if std::mem::replace(&mut self.ended, true) {
            return;
        }
        let now = now();
        let mut state = self.watch.0.lock();
        let Some(mut call) = state.active.remove(&self.id) else { return };
        end_phase(&mut call, now);
        call["endedAt"] = now.into();
        call["durationMs"] = (now - call["startedAt"].as_i64().unwrap_or(now)).into();
        call["status"] = if error.is_some() { "error" } else { "success" }.into();
        call["error"] = short(&error.into(), 500);
        let service = call["integrationId"].as_str().unwrap_or_default().to_owned();
        state.stats.entry(service).or_default().add(&call);
        state.ended.push_back(Arc::new(call));
        if state.ended.len() > MAX_WATCHED {
            state.ended.pop_front();
        }
    }
}

impl Drop for Watched {
    /// Whoever asked does not wait any more.
    fn drop(&mut self) {
        self.finish(Some("It was given up"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_happened_is_kept_without_secrets() {
        let watch = Arc::new(Watch::default());
        let start = || watch.start("slack", "send", Some("p".into()), None);
        let mut one = start();
        one.phase("action_run");
        one.http(&json!({
            "seq": 1, "method": "POST", "url": "https://a.example/x?key=1", "requestBody": r#"{"token":"abc","a":1}"#,
            "requestHeaders": { "Authorization": "Bearer abc", "Accept": "a/b" },
        }));
        let active = watch.active(0);
        assert_eq!(active[0]["activeHttp"]["url"], "https://a.example/x");
        assert_eq!(watch.active(60_000), json!([]));
        one.http(&json!({ "seq": 1, "statusCode": 200, "durationMs": 7, "responseBody": "ok", "responseHeaders": {} }));
        let traces = one.end(None);
        assert_eq!(traces[0]["requestBody"], r#"{"token":"[REDACTED]","a":1}"#);
        assert_eq!(traces[0]["requestHeaders"], json!({ "Authorization": "[REDACTED]", "Accept": "a/b" }));
        assert_eq!(watch.call(active[0]["id"].as_str().unwrap())["status"], "success");

        drop(start());
        let stats = watch.stats("slack");
        assert_eq!((&stats["totalCalls"], &stats["errorCount"], &stats["lastError"]), (&json!(2), &json!(1), &json!("It was given up")));
        assert_eq!(stats["slowestHttp"][0]["durationMs"], 7);
        assert_eq!(watch.stats("other"), Value::Null);
        for _ in 0..MAX_WATCHED * 2 {
            start().end(Some("no"));
        }
        assert_eq!(watch.0.lock().ended.len(), MAX_WATCHED);
        assert_eq!(watch.history("slack", 3).as_array().unwrap().len(), 3);
        assert_eq!(watch.0.lock().stats["slack"].times.len(), MAX_WATCHED_TIMES);
        assert!(watch.0.lock().active.is_empty());
    }
}
