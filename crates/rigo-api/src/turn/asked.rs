//! Questions of tools to the user, who sees them in the chat. The tool waits for
//! the answer.

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::{sync::{mpsc, watch}, time::timeout};
use uuid::Uuid;

use crate::limits::{ANSWER_TIMEOUT, MAX_ASKED};

/// What a tool wants to know before it does something.
#[derive(Debug, PartialEq)]
pub struct Question {
    prompt: String,
    kind: Option<String>,
    choices: Vec<Value>,
    free: bool,
    /// The argument that the answer is for, and its type.
    argument: Option<(String, String)>,
    /// The answer that means no.
    no: Option<String>,
}

impl Question {
    /// From what a tool answered.
    pub fn read(answer: &Value) -> Option<Self> {
        let asked = &answer["structuredContent"]["userInputRequest"];
        let text = |of: &Value, name: &str| of[name].as_str().map(str::to_owned);
        let choices = asked["choices"].as_array().into_iter().flatten().filter_map(|one| {
            Some(json!({ "label": one["label"].as_str()?, "value": one["value"].as_str()? }))
        });
        let to = &asked["resubmit"];
        Some(Self {
            prompt: text(asked, "prompt")?,
            kind: text(asked, "kind"),
            choices: choices.take(100).collect(),
            free: asked["allowFreeform"] == true,
            argument: text(to, "param").map(|name| (name, text(to, "type").unwrap_or_default())),
            no: text(asked, "cancelValue"),
        })
    }

    pub fn is_no(&self, answer: &str) -> bool {
        self.no.as_deref() == Some(answer)
    }

    /// Puts an answer where the tool wants it.
    pub fn put(&self, answer: &str, arguments: &mut Value) {
        let Some((name, kind)) = &self.argument else { return };
        arguments[name.as_str()] = match kind.as_str() {
            "boolean" => (matches!(answer, "true" | "1") || answer.eq_ignore_ascii_case("yes")).into(),
            "number" => answer.trim().parse::<f64>().map_or_else(|_| answer.into(), |number| crate::db::plain(number.into())),
            _ => answer.into(),
        };
    }
}

struct Waiting {
    id: String,
    /// The same one is asked once, also when a tool runs several times at once.
    same: Option<String>,
    answer: watch::Sender<Option<String>>,
}

pub struct Asked {
    waiting: Mutex<Vec<Waiting>>,
    show: mpsc::Sender<Value>,
}

impl Asked {
    /// Also what is to be shown.
    pub fn new() -> (Self, mpsc::Receiver<Value>) {
        let (show, shown) = mpsc::channel(MAX_ASKED);
        (Self { waiting: Mutex::default(), show }, shown)
    }

    /// Waits for the answer to a question of a server. There is none when it takes
    /// too long, or too many others wait.
    pub async fn ask(&self, project: Uuid, server: &str, question: &Question) -> Option<String> {
        let kind = question.kind.as_deref().unwrap_or("generic");
        let mut values: Vec<_> = question.choices.iter().filter_map(|one| one["value"].as_str()).collect();
        values.sort_unstable();
        let same = (!values.is_empty()).then(|| format!("{server}:{kind}:{}", values.join("|")));
        let (mut answer, new) = {
            let mut waiting = self.waiting.lock();
            // Nobody waits for them any more.
            waiting.retain(|one| !one.answer.is_closed());
            if let Some(known) = waiting.iter().find(|one| same.is_some() && one.same == same) {
                (known.answer.subscribe(), None)
            } else if waiting.len() >= MAX_ASKED {
                return None;
            } else {
                let (id, (sender, answer)) = (Uuid::new_v4().to_string(), watch::channel(None));
                waiting.push(Waiting { id: id.clone(), same, answer: sender });
                (answer, Some(id))
            }
        };
        if let Some(id) = new {
            let mut shown = json!({
                "requestId": id, "projectId": project.to_string(), "prompt": question.prompt, "allowFreeform": question.free,
            });
            if let Some(kind) = &question.kind {
                shown["kind"] = kind.as_str().into();
            }
            if !question.choices.is_empty() {
                shown["choices"] = question.choices.clone().into();
            }
            self.show.send(shown).await.ok()?;
        }
        let given = timeout(ANSWER_TIMEOUT, answer.wait_for(Option::is_some)).await;
        given.ok()?.ok()?.clone()
    }

    /// Whether there was such a question.
    pub fn answer(&self, id: &str, answer: &str) -> bool {
        let mut waiting = self.waiting.lock();
        let Some(at) = waiting.iter().position(|one| one.id == id && !one.answer.is_closed()) else { return false };
        waiting.remove(at).answer.send_replace(Some(answer.to_owned()));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(kind: &str) -> Question {
        Question::read(&json!({ "structuredContent": { "userInputRequest": {
            "prompt": "Which?", "choices": [{ "label": "One", "value": "1" }, { "label": 2 }], "cancelValue": "no",
            "resubmit": { "param": "which", "type": kind },
        } } })).unwrap()
    }

    #[tokio::test]
    async fn the_same_is_asked_once() {
        let (asked, mut shown) = Asked::new();
        let one = question("number");
        let work = async {
            let first = shown.recv().await.unwrap();
            assert_eq!((&first["choices"], &first["allowFreeform"]), (&json!([{ "label": "One", "value": "1" }]), &json!(false)));
            assert!(!asked.answer("other", "1") && asked.answer(first["requestId"].as_str().unwrap(), "1"));
            assert!(shown.try_recv().is_err() && !asked.answer(first["requestId"].as_str().unwrap(), "1"));
        };
        let ask = || asked.ask(Uuid::nil(), "s", &one);
        let (a, b, ()) = tokio::join!(ask(), ask(), work);
        assert_eq!((a.as_deref(), b.as_deref()), (Some("1"), Some("1")));
        // One that nobody waits for is forgotten.
        assert!(timeout(std::time::Duration::from_millis(20), ask()).await.is_err());
        assert!(!asked.answer(shown.recv().await.unwrap()["requestId"].as_str().unwrap(), "1"));
    }

    #[test]
    fn answers_have_a_type() {
        for (kind, answer, wanted) in [("number", "2", json!(2)), ("number", "x", json!("x")), ("boolean", "Yes", json!(true)), ("", "a", json!("a"))] {
            let mut arguments = json!({ "a": 1 });
            question(kind).put(answer, &mut arguments);
            assert_eq!(arguments, json!({ "a": 1, "which": wanted }));
        }
        assert!(question("").is_no("no") && !question("").is_no("1"));
        assert_eq!(Question::read(&json!({ "content": [] })), None);
    }
}
