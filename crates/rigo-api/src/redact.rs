//! Leaves out what looks like a secret, from text that admins of the platform
//! may read. Rather too much than too little.

use std::{borrow::Cow, sync::LazyLock};

use regex::Regex;
use serde_json::Value;

const SECRET: &str = "api[_-]?key|secret|token|access[_-]?key|private[_-]?key|pass(?:word|wd)?|pwd";

static PATTERNS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    let pair = format!(r#"(?i)\b({SECRET})\s*[:=]\s*[^\s,;)"']+"#);
    let patterns = [
        (r"(?i)(authorization:\s*(?:bearer|basic)\s+)[a-z0-9._\-+/=]{8,}", "$1[REDACTED]"),
        (r"\bey[a-zA-Z0-9_-]{10,}\.[a-zA-Z0-9_-]{10,}\.[a-zA-Z0-9_-]{10,}", "[JWT_REDACTED]"),
        (pair.as_str(), "$1=[REDACTED]"),
        (
            r"(?i)\b((?:postgres|postgresql|mysql|mongodb(?:\+srv)?|redis)://)([^:@\s]*:)([^@\s]+)(@)",
            "$1$2[REDACTED]$4",
        ),
        (r"\bAKIA[0-9A-Z]{16}\b", "[AWS_KEY_REDACTED]"),
        (r"(?i)\b[a-f0-9]{40,}\b", "[HEX_REDACTED]"),
        (r"\bsk_(?:live|test)_[a-zA-Z0-9]{16,}", "[STRIPE_KEY_REDACTED]"),
        (r"\bghp_[a-zA-Z0-9]{30,}\b", "[GITHUB_PAT_REDACTED]"),
    ];
    patterns.map(|(pattern, instead)| (Regex::new(pattern).expect("a constant"), instead)).into()
});

/// The name of a field with a secret.
static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("(?i)(?:{SECRET})$")).expect("a constant"));

pub fn text(text: &str) -> String {
    let mut text = Cow::from(text);
    for (pattern, instead) in PATTERNS.iter() {
        if let Cow::Owned(changed) = pattern.replace_all(&text, *instead) {
            text = changed.into();
        }
    }
    text.into_owned()
}

/// All text in it.
pub fn json(value: Value) -> Value {
    match value {
        Value::String(secret) => text(&secret).into(),
        Value::Array(items) => items.into_iter().map(json).collect(),
        Value::Object(fields) => {
            let field = |(name, value): (String, Value)| {
                let value =
                    if value.is_string() && NAME.is_match(&name) { "[REDACTED]".into() } else { json(value) };
                (name, value)
            };
            Value::Object(fields.into_iter().map(field).collect())
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn secrets_are_left_out() {
        for (given, shown) in [
            ("Authorization: Bearer abcdefgh.ij", "Authorization: Bearer [REDACTED]"),
            ("a eyJhbGciOiJI.eyJzdWIiOiIx.c2lnbmF0dXJl b", "a [JWT_REDACTED] b"),
            ("Password: x, api-key=y; tokens: 3", "Password=[REDACTED], api-key=[REDACTED]; tokens: 3"),
            ("redis://:p@h mysql://u:p@h/d", "redis://:[REDACTED]@h mysql://u:[REDACTED]@h/d"),
            ("nothing to hide", "nothing to hide"),
        ] {
            assert_eq!(super::text(given), shown);
        }
        assert_eq!(
            super::json(json!([{ "apiKey": "x", "token": 3, "say": ["secret=x", null] }])),
            json!([{ "apiKey": "[REDACTED]", "token": 3, "say": ["secret=[REDACTED]", null] }])
        );
    }
}
