//! Plans that the AI makes before it builds.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

/// The steps of a plan in Markdown: its headings and boxes to tick.
pub fn steps(plan: &str) -> Vec<Value> {
    static STEP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:##\s+(?:(?:Step\s+)?\d+[.:]\s*)?|-\s+\[[ x]\]\s+)(.+)").expect("a valid pattern")
    });
    let mut steps: Vec<(&str, Vec<&str>)> = Vec::new();
    for line in plan.lines() {
        if let Some(found) = STEP.captures(line) {
            steps.push((found.get(1).map_or("", |title| title.as_str().trim()), Vec::new()));
        } else if let Some((_, about)) = steps.last_mut()
            && !line.trim().is_empty()
        {
            about.push(line.trim());
        }
    }
    let shown = steps.iter().zip(1..).map(|((title, about), number)| {
        json!({
            "id": format!("plan-step-{number}"), "order": number, "title": title, "description": about.join("\n"),
            "status": "pending",
        })
    });
    shown.collect()
}

/// The plan in an answer, if it has one.
pub fn find(answer: &str) -> Option<String> {
    static TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^#\s+Plan").expect("a valid pattern"));
    if let Some(title) = TITLE.find(answer) {
        return Some(answer[title.start()..].trim().to_owned());
    }
    let answer = answer.trim();
    let structured = answer.contains("##") && ["Step", "Task", "Phase"].iter().any(|word| answer.contains(word));
    (structured || answer.chars().count() > 200).then(|| format!("# Plan\n\n{answer}"))
}

/// What a tool wants to be shown, when that is of the kind `wanted`. It is in its
/// result, or in a text in there.
pub fn hint(result: &Value, wanted: &str) -> Option<Value> {
    let read = |text: &Value| serde_json::from_str::<Value>(text.as_str()?).ok();
    let found = if result.is_string() { read(result)? } else { result.clone() };
    let inside = ["output", "textResultForLlm"].map(|name| read(&found[name]));
    std::iter::once(Some(found)).chain(inside).flatten().find(|found| found["_sseHint"] == wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_read() {
        let plan = "# Plan\nintro\n## Step 1: Set up\n\n first \n second\n## 2. Build\n- [ ] Test\n- [x] Done: all\n";
        let steps = steps(plan);
        let titles: Vec<_> = steps.iter().map(|step| step["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["Set up", "Build", "Test", "Done: all"]);
        assert_eq!(steps[0]["description"], "first\nsecond");
        assert_eq!(steps[3]["id"], "plan-step-4");
    }

    #[test]
    fn plans_are_found() {
        assert_eq!(find("Sure!\n# Plan\n1. a ").as_deref(), Some("# Plan\n1. a"));
        assert_eq!(find("## Step 1\nx").as_deref(), Some("# Plan\n\n## Step 1\nx"));
        assert_eq!(find("No."), None);
        assert!(find(&"long ".repeat(50)).is_some());
    }

    #[test]
    fn hints_are_found() {
        let hint = |result: Value| hint(&result, "x").map(|found| found["a"].clone());
        assert_eq!(hint(json!({ "_sseHint": "x", "a": 1 })), Some(json!(1)));
        assert_eq!(hint(json!({ "output": "{\"_sseHint\":\"x\",\"a\":2}" })), Some(json!(2)));
        assert_eq!(hint(json!("{\"textResultForLlm\":\"{\\\"_sseHint\\\":\\\"x\\\",\\\"a\\\":3}\"}")), Some(json!(3)));
        assert_eq!(hint(json!({ "_sseHint": "y" })), None);
        assert_eq!(hint(json!("text")), None);
    }
}
