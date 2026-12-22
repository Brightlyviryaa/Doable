//! Checks input the way zod 3 does, with the same messages, which clients
//! show. Only what the routes use.

use std::{borrow::Cow, sync::{LazyLock, OnceLock}};

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::db::plain;

pub enum Schema {
    Any,
    Bool,
    Text(Vec<Rule>),
    Number { whole: bool, min: Option<f64>, max: Option<f64> },
    /// A whole number from 1.
    Positive,
    /// An object with any fields.
    Record,
    /// An object with any fields, all of them text.
    Texts,
    Object(Vec<(&'static str, Schema)>),
    /// With the fewest and the most items it may have.
    List(Box<Schema>, usize, usize),
    OneOf(&'static [&'static str]),
    Optional(Box<Schema>),
    /// What a missing value is.
    Default(Box<Schema>, Value),
    Nullable(Box<Schema>),
    /// The object whose field has this value.
    Tagged(&'static str, Vec<(&'static str, Schema)>),
    /// The first, then a change to the text, then the second.
    Then(Box<Schema>, fn(&str) -> String, Box<Schema>),
}

pub enum Rule {
    Trim,
    Min(usize, Option<&'static str>),
    Max(usize, Option<&'static str>),
    Uuid,
    Url,
    /// A regular expression, and what to say when it does not match.
    Pattern(fn(&str) -> bool, &'static str),
}

pub use Schema::{Any, Bool, Positive};

pub fn text() -> Schema {
    Schema::Text(Vec::new())
}

pub fn uuid() -> Schema {
    text().rule(Rule::Uuid)
}

pub fn object<const N: usize>(fields: [(&'static str, Schema); N]) -> Schema {
    Schema::Object(fields.into())
}

pub fn one_of(names: &'static [&'static str]) -> Schema {
    Schema::OneOf(names)
}

pub fn list(items: Schema) -> Schema {
    Schema::List(items.into(), 0, usize::MAX)
}

/// A whole number that is not negative.
pub fn count() -> Schema {
    Schema::Number { whole: true, min: Some(0.0), max: None }
}

impl Schema {
    pub fn rule(self, rule: Rule) -> Self {
        let Self::Text(mut rules) = self else { return self };
        rules.push(rule);
        Self::Text(rules)
    }

    pub fn min(self, least: usize) -> Self {
        if let Self::List(items, _, most) = self {
            return Self::List(items, least, most);
        }
        self.rule(Rule::Min(least, None))
    }

    pub fn max(self, most: usize) -> Self {
        if let Self::List(items, least, _) = self {
            return Self::List(items, least, most);
        }
        self.rule(Rule::Max(most, None))
    }

    pub fn trim(self) -> Self {
        self.rule(Rule::Trim)
    }

    pub fn optional(self) -> Self {
        Self::Optional(self.into())
    }

    pub fn default(self, value: impl Into<Value>) -> Self {
        Self::Default(self.into(), value.into())
    }

    pub fn nullable(self) -> Self {
        Self::Nullable(self.into())
    }

    pub fn nullish(self) -> Self {
        self.nullable().optional()
    }

    /// The input without unknown fields, or what is wrong with it.
    pub fn parse(&self, value: &Value) -> Result<Value, Vec<Value>> {
        self.given(Some(value))
    }

    fn given(&self, value: Option<&Value>) -> Result<Value, Vec<Value>> {
        let mut issues = Vec::new();
        let parsed = self.check(value, &mut Vec::new(), &mut issues);
        if issues.is_empty() { Ok(parsed.unwrap_or_default()) } else { Err(issues) }
    }

    /// `None` when the value is missing or of the wrong type.
    fn check(&self, value: Option<&Value>, path: &mut Vec<Value>, issues: &mut Vec<Value>) -> Option<Value> {
        let mut wrong = |expected: &str| {
            issues.push(invalid_type(expected, value, path));
            None
        };
        match self {
            Any => value.cloned().map(plain),
            Bool => match value {
                Some(Value::Bool(_)) => value.cloned(),
                _ => wrong("boolean"),
            },
            Self::Text(rules) => match value {
                Some(Value::String(text)) => Some(check_text(text, rules, path, issues).into()),
                _ => wrong("string"),
            },
            Self::Number { whole, min, max } => {
                let Some(number) = value.and_then(Value::as_f64) else { return wrong("number") };
                if *whole && number.fract() != 0.0 {
                    issues.push(json!({
                        "code": "invalid_type", "expected": "integer", "received": "float",
                        "message": "Expected integer, received float", "path": path,
                    }));
                }
                let mut bound = |code: &str, name: &str, limit: f64, words: &str| {
                    let limit = plain(limit.into());
                    let message = format!("Number must be {words} than or equal to {limit}");
                    issues.push(json!({
                        "code": code, name: limit, "type": "number", "inclusive": true, "exact": false,
                        "message": message, "path": path,
                    }));
                };
                if let Some(min) = min.filter(|min| number < *min) {
                    bound("too_small", "minimum", min, "greater");
                }
                if let Some(max) = max.filter(|max| number > *max) {
                    bound("too_big", "maximum", max, "less");
                }
                value.cloned().map(plain)
            }
            Self::Positive => {
                let whole = Self::Number { whole: true, min: None, max: None };
                let number = whole.check(value, path, issues)?;
                if number.as_f64().is_some_and(|number| number <= 0.0) {
                    issues.push(json!({
                        "code": "too_small", "minimum": 0, "type": "number", "inclusive": false, "exact": false,
                        "message": "Number must be greater than 0", "path": path,
                    }));
                }
                Some(number)
            }
            Self::Record => match value {
                Some(Value::Object(_)) => value.cloned().map(plain),
                _ => wrong("object"),
            },
            Self::Texts => match value {
                Some(Value::Object(fields)) => {
                    for (name, value) in fields.iter().filter(|(_, value)| !value.is_string()) {
                        path.push(name.as_str().into());
                        issues.push(invalid_type("string", Some(value), path));
                        path.pop();
                    }
                    value.cloned()
                }
                _ => wrong("object"),
            },
            Self::Object(fields) => {
                let Some(Value::Object(given)) = value else { return wrong("object") };
                let mut parsed = Map::new();
                for (name, schema) in fields {
                    path.push((*name).into());
                    if let Some(field) = schema.check(given.get(*name), path, issues) {
                        parsed.insert((*name).into(), field);
                    }
                    path.pop();
                }
                Some(parsed.into())
            }
            Self::List(schema, least, most) => {
                let Some(Value::Array(given)) = value else { return wrong("array") };
                let mut size = |code: &str, name: &str, limit: usize, words: &str| {
                    issues.push(json!({
                        "code": code, name: limit, "type": "array", "inclusive": true, "exact": false,
                        "message": format!("Array must contain at {words} {limit} element(s)"), "path": path,
                    }));
                };
                if given.len() < *least {
                    size("too_small", "minimum", *least, "least");
                }
                if given.len() > *most {
                    size("too_big", "maximum", *most, "most");
                    // Not worth looking at each.
                    return None;
                }
                let mut items = Vec::with_capacity(given.len());
                for (index, item) in given.iter().enumerate() {
                    path.push(index.into());
                    items.extend(schema.check(Some(item), path, issues));
                    path.pop();
                }
                Some(items.into())
            }
            Self::OneOf(names) => {
                let expected = format!("'{}'", names.join("' | '"));
                let Some(Value::String(given)) = value else { return wrong(&expected) };
                if !names.contains(&given.as_str()) {
                    issues.push(json!({
                        "code": "invalid_enum_value", "received": given, "options": names, "path": path,
                        "message": format!("Invalid enum value. Expected {expected}, received '{given}'"),
                    }));
                }
                Some(given.as_str().into())
            }
            Self::Default(schema, default) => match value {
                None => Some(default.clone()),
                _ => schema.check(value, path, issues),
            },
            Self::Optional(schema) => value.and_then(|value| schema.check(Some(value), path, issues)),
            Self::Nullable(schema) => match value {
                Some(Value::Null) => Some(Value::Null),
                _ => schema.check(value, path, issues),
            },
            Self::Tagged(tag, options) => {
                let Some(Value::Object(given)) = value else { return wrong("object") };
                let chosen = given.get(*tag).and_then(Value::as_str);
                if let Some((name, schema)) = options.iter().find(|(name, _)| Some(*name) == chosen) {
                    let mut parsed = schema.check(value, path, issues)?;
                    parsed[*tag] = (*name).into();
                    return Some(parsed);
                }
                let names: Vec<_> = options.iter().map(|(name, _)| *name).collect();
                path.push((*tag).into());
                issues.push(json!({
                    "code": "invalid_union_discriminator", "options": names, "path": path,
                    "message": format!("Invalid discriminator value. Expected '{}'", names.join("' | '")),
                }));
                path.pop();
                None
            }
            Self::Then(first, change, second) => {
                let before = issues.len();
                let parsed = first.check(value, path, issues)?;
                if issues.len() > before {
                    return None;
                }
                second.check(Some(&change(parsed.as_str()?).into()), path, issues)
            }
        }
    }
}

fn invalid_type(expected: &str, value: Option<&Value>, path: &[Value]) -> Value {
    let received = match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    };
    let message = match value {
        None => "Required".into(),
        Some(_) => format!("Expected {expected}, received {received}"),
    };
    json!({ "code": "invalid_type", "expected": expected, "received": received, "path": path, "message": message })
}

fn check_text(text: &str, rules: &[Rule], path: &[Value], issues: &mut Vec<Value>) -> String {
    let mut text = Cow::from(text);
    for rule in rules {
        // JavaScript counts UTF-16 units.
        let length = text.encode_utf16().count();
        let size = |code: &str, name: &str, limit: usize, message: String| {
            json!({
                "code": code, name: limit, "type": "string", "inclusive": true, "exact": false,
                "message": message, "path": path,
            })
        };
        match rule {
            Rule::Trim => text = trim(&text).to_owned().into(),
            Rule::Min(least, message) if length < *least => {
                let message = message.map_or_else(
                    || format!("String must contain at least {least} character(s)"),
                    str::to_owned,
                );
                issues.push(size("too_small", "minimum", *least, message));
            }
            Rule::Max(most, message) if length > *most => {
                let message =
                    message.map_or_else(|| format!("String must contain at most {most} character(s)"), str::to_owned);
                issues.push(size("too_big", "maximum", *most, message));
            }
            Rule::Uuid if !is_uuid(&text) => issues.push(json!({
                "validation": "uuid", "code": "invalid_string", "message": "Invalid uuid", "path": path,
            })),
            Rule::Url if reqwest::Url::parse(&text).is_err() => issues.push(json!({
                "validation": "url", "code": "invalid_string", "message": "Invalid url", "path": path,
            })),
            Rule::Pattern(matches, message) if !matches(&text) => issues.push(json!({
                "validation": "regex", "code": "invalid_string", "message": message, "path": path,
            })),
            _ => {}
        }
    }
    text.into_owned()
}

/// What `String.trim()` removes.
pub fn trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

pub fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// `#` and six hexadecimal digits.
pub fn is_email(text: &str) -> bool {
    static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?i)[a-z0-9_'+\-.]*[a-z0-9_+-]@([a-z0-9][a-z0-9-]*\.)+[a-z]{2,}$").expect("a constant")
    });
    !text.starts_with('.') && !text.contains("..") && EMAIL.is_match(text)
}

pub fn is_color(text: &str) -> bool {
    text.len() == 7 && text.starts_with('#') && text[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Text without anything that looks like a tag.
pub fn without_tags(text: &str) -> String {
    static TAG: OnceLock<Regex> = OnceLock::new();
    let tag = TAG.get_or_init(|| Regex::new("<[^>]*>").expect("a valid pattern"));
    trim(&tag.replace_all(text, "")).to_owned()
}

/// `error.flatten().fieldErrors`: the messages for each field.
pub fn by_field(issues: &[Value]) -> Value {
    let mut fields = Map::new();
    for issue in issues {
        let Some(field) = issue["path"][0].as_str() else { continue };
        let messages = fields.entry(field).or_insert_with(|| json!([]));
        if let Value::Array(messages) = messages {
            messages.push(issue["message"].clone());
        }
    }
    fields.into()
}

/// `error.flatten()`.
pub fn flatten(issues: &[Value]) -> Value {
    let whole = issues.iter().filter(|issue| issue["path"].as_array().is_none_or(Vec::is_empty));
    let form: Vec<_> = whole.map(|issue| issue["message"].clone()).collect();
    json!({ "formErrors": form, "fieldErrors": by_field(issues) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_and_tags() {
        assert_eq!(trim("\u{feff}\u{a0} a b\n"), "a b");
        assert_eq!(without_tags(" <b>Hi</b> <script>x "), "Hi x");
        assert_eq!(without_tags("<img src=x>"), "");
    }

    #[test]
    fn lengths_are_those_of_javascript() {
        // Two units each.
        assert!(text().max(2).parse(&"😀".into()).is_ok());
        assert!(text().max(3).parse(&"😀😀".into()).is_err());
    }

    #[test]
    fn unknown_fields_are_dropped_and_missing_ones_stay_missing() {
        let schema = object([("a", Bool.optional()), ("b", text().nullish())]);
        assert_eq!(schema.parse(&json!({ "b": null, "c": 1 })).unwrap(), json!({ "b": null }));
    }
}
