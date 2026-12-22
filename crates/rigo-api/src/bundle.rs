//! Environments as files: what the marketplace keeps of a listing, and what can
//! be imported. Either JSON, or a zip with the skills and rules where Claude Code
//! and Cursor look for them.
//!
//! Connectors are left out, since they come with credentials.

use std::{
    collections::BTreeMap,
    io::{Cursor, Read, Write},
    sync::LazyLock,
};

use chrono::Utc;
use regex::Regex;
use serde_json::{Map, Value, json};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{
    db::iso,
    limits::{MAX_BUNDLE, MAX_BUNDLE_FILES},
    zod::{Rule, Schema, list, object, one_of, text},
};

pub const JSON: &str = "doable.json.v1";
pub const ZIP: &str = "standards.zip.v1";

const MANIFEST: &str = "doable.manifest.json";
const PLUGIN: &str = "plugin.json";
const RULES: &str = ".cursor/rules/";

static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
    let name = || text().min(1).max(100);
    let short = || text().max(400).optional();
    let file = |content| object([("filename", text().min(1).max(200)), ("content", content)]);
    object([
        ("schemaVersion", one_of(&["1.0.0"])),
        ("format", one_of(&[JSON, ZIP])),
        ("exportedAt", text().max(40)),
        (
            "metadata",
            object([
                ("name", text().min(1).max(120)),
                ("slug", text().max(120).rule(Rule::Pattern(is_slug, "Invalid")).optional()),
                ("description", text().max(2000).default("")),
                ("icon", text().max(50).default("box")),
                ("color", text().max(20).default("blue")),
                ("version", text().max(20).default("1.0.0")),
                ("tags", list(text().max(40)).max(20).default(json!([]))),
            ]),
        ),
        (
            "skills",
            list(object([
                ("name", name()),
                ("description", short()),
                ("content", text()),
                ("scope", one_of(&["workspace", "project"]).default("workspace")),
            ]))
            .default(json!([])),
        ),
        (
            "rules",
            list(object([
                ("name", name()),
                ("content", text()),
                ("filePatterns", list(text().max(200)).max(50).default(json!([]))),
            ]))
            .default(json!([])),
        ),
        ("instructions", list(file(text())).default(json!([]))),
        ("knowledge", list(file(text().optional())).default(json!([]))),
    ])
});

pub fn is_slug(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

fn items<'a>(manifest: &'a Value, kind: &str) -> &'a [Value] {
    manifest[kind].as_array().map(Vec::as_slice).unwrap_or_default()
}

fn field<'a>(item: &'a Value, name: &str) -> &'a str {
    item[name].as_str().unwrap_or_default()
}

/// How much is in it, as listings show.
pub fn summary(manifest: &Value) -> Value {
    let [skills, rules, knowledge] = ["skills", "rules", "knowledge"].map(|kind| items(manifest, kind).len());
    let mut permissions = Vec::new();
    // In the order of the alphabet.
    for (count, one, end) in [
        (knowledge, "knowledge file", " to your context"),
        (rules, "rule", " that auto-attach to matching files"),
        (skills, "skill", " to your AI"),
    ] {
        if count > 0 {
            permissions.push(format!("Add {count} {one}{}{end}", if count == 1 { "" } else { "s" }));
        }
    }
    permissions.sort();
    json!({
        "skills": skills, "rules": rules, "knowledge": knowledge, "connectors": 0,
        "permissions": permissions, "requiresReview": false,
    })
}

pub fn encode(manifest: &Value, format: &str) -> Result<Vec<u8>, String> {
    let mut manifest = manifest.clone();
    manifest["format"] = format.into();
    let bytes = if format == ZIP { pack(&manifest)? } else { manifest.to_string().into_bytes() };
    if bytes.len() > MAX_BUNDLE { Err("Bundle is too large".into()) } else { Ok(bytes) }
}

pub fn decode(bytes: &[u8], format: &str) -> Result<Value, String> {
    let manifest = match format {
        ZIP => unpack(bytes, "")?,
        _ => serde_json::from_slice(bytes).map_err(|error| error.to_string())?,
    };
    check(&manifest)
}

/// Reads the bundle in a folder of a repository, as GitHub packs it: everything
/// is in one more folder, named after the repository.
pub fn decode_repository(bytes: &[u8], folder: &str) -> Result<Value, String> {
    let manifest = check(&unpack(bytes, &format!("*/{folder}"))?)?;
    if ["skills", "rules", "instructions", "knowledge"].iter().all(|kind| items(&manifest, kind).is_empty()) {
        return Err("No skills, rules, instructions or knowledge files found".into());
    }
    Ok(manifest)
}

fn check(manifest: &Value) -> Result<Value, String> {
    SCHEMA.parse(manifest).map_err(|issues| {
        let issue = issues.first().cloned().unwrap_or_default();
        let parts = issue["path"].as_array().into_iter().flatten();
        let place: Vec<_> = parts.map(|part| part.as_str().map_or_else(|| part.to_string(), str::to_owned)).collect();
        format!("{}: {}", place.join("."), field(&issue, "message"))
    })
}

fn pack(manifest: &Value) -> Result<Vec<u8>, String> {
    let metadata = &manifest["metadata"];
    let mut files = BTreeMap::new();
    let mut names: [Vec<String>; 3] = Default::default();
    for skill in items(manifest, "skills") {
        let name = format!("skills/{}/SKILL.md", slug(field(skill, "name")));
        let mut head = format!("name: {}\n", scalar(field(skill, "name")));
        if !field(skill, "description").is_empty() {
            head += &format!("description: {}\n", scalar(field(skill, "description")));
        }
        head += &format!("scope: {}\n", field(skill, "scope"));
        files.insert(name.clone(), format!("---\n{head}---\n\n{}", field(skill, "content")));
        names[0].push(name);
    }
    for rule in items(manifest, "rules") {
        let name = format!("{RULES}{}.mdc", slug(field(rule, "name")));
        let mut content = field(rule, "content").to_owned();
        if !items(rule, "filePatterns").is_empty() {
            content = format!("---\nglobs: {}\n---\n\n{content}", rule["filePatterns"]);
        }
        files.insert(name.clone(), content);
        names[1].push(name);
    }
    for (kind, names) in [("instructions", None), ("knowledge", Some(&mut names[2]))] {
        let mut added = Vec::new();
        for file in items(manifest, kind) {
            let name = format!("{kind}/{}", file_name(field(file, "filename")));
            files.insert(name.clone(), field(file, "content").to_owned());
            added.push(name);
        }
        if let Some(names) = names {
            *names = added;
        }
    }
    let [skills, rules, knowledge] = names;
    let plugin = json!({
        "name": metadata["slug"].as_str().map_or_else(|| slug(field(metadata, "name")), str::to_owned),
        "displayName": metadata["name"], "description": metadata["description"], "version": metadata["version"],
        "icon": metadata["icon"], "tags": metadata["tags"], "skills": skills, "rules": rules, "knowledge": knowledge,
    });
    files.insert(PLUGIN.into(), format!("{plugin:#}"));
    files.insert(MANIFEST.into(), format!("{manifest:#}"));

    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content) in files {
        zip.start_file(name, SimpleFileOptions::default()).map_err(|error| error.to_string())?;
        zip.write_all(content.as_bytes()).map_err(|error| error.to_string())?;
    }
    Ok(zip.finish().map_err(|error| error.to_string())?.into_inner())
}

/// Finds the bundle in a folder, in which `*` stands for any one name.
fn unpack(bytes: &[u8], folder: &str) -> Result<Value, String> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|error| error.to_string())?;
    if zip.len() > MAX_BUNDLE_FILES {
        return Err(format!("More than {MAX_BUNDLE_FILES} files"));
    }
    let mut left = MAX_BUNDLE as u64;
    let mut files = Vec::new();
    for index in 0..zip.len() {
        let file = zip.by_index(index).map_err(|error| error.to_string())?;
        let name = file.name().map_err(|error| error.to_string())?.into_owned();
        let Some(name) = within(&name, folder).filter(|name| kind(name).is_some()).map(str::to_owned) else {
            continue;
        };
        // What the zip says about the size may be wrong.
        let mut content = Vec::new();
        file.take(left + 1).read_to_end(&mut content).map_err(|error| error.to_string())?;
        left = left.checked_sub(content.len() as u64).ok_or("Bundle is too large")?;
        files.push((name, String::from_utf8_lossy(&content).into_owned()));
    }

    if let Some((_, manifest)) = files.iter().find(|(name, _)| name == MANIFEST) {
        let mut manifest: Value = serde_json::from_str(manifest).map_err(|error| error.to_string())?;
        if let Some(manifest) = manifest.as_object_mut() {
            manifest.insert("format".into(), ZIP.into());
        }
        return Ok(manifest);
    }
    let mut manifest = json!({
        "schemaVersion": "1.0.0", "format": ZIP, "exportedAt": iso(Utc::now()),
        "metadata": { "name": "Imported bundle" },
        "skills": [], "rules": [], "instructions": [], "knowledge": [],
    });
    for (path, content) in files {
        let Some((kind, name)) = kind(&path) else { continue };
        let item = match kind {
            "metadata" => {
                let plugin: Value = serde_json::from_str(&content).unwrap_or_default();
                for name in ["name", "description", "version", "tags"] {
                    if let Some(value) = plugin.get(name).filter(|value| !value.is_null()) {
                        manifest["metadata"][name] = value.clone();
                    }
                }
                continue;
            }
            "skills" => {
                let (head, content) = front_matter(&content);
                let scope = if head.get("scope").is_some_and(|scope| scope == "project") { "project" } else { "workspace" };
                let mut skill = json!({ "name": name, "content": content, "scope": scope });
                for name in ["name", "description"] {
                    if let Some(Value::String(text)) = head.get(name) {
                        skill[name] = text.as_str().into();
                    }
                }
                skill
            }
            "rules" => {
                let (head, content) = front_matter(&content);
                let patterns = match head.get("globs") {
                    Some(Value::Array(globs)) => globs.iter().filter(|glob| glob.is_string()).cloned().collect(),
                    Some(Value::String(glob)) => vec![glob.as_str().into()],
                    _ => Vec::new(),
                };
                json!({ "name": name, "content": content, "filePatterns": patterns })
            }
            _ => json!({ "filename": name, "content": content }),
        };
        if let Some(items) = manifest[kind].as_array_mut() {
            items.push(item);
        }
    }
    Ok(manifest)
}

fn within<'a>(path: &'a str, folder: &str) -> Option<&'a str> {
    let mut path = path;
    for part in folder.split('/').filter(|part| !part.is_empty()) {
        let (first, rest) = path.split_once('/')?;
        if part != "*" && part != first {
            return None;
        }
        path = rest;
    }
    Some(path).filter(|path| !path.is_empty() && !path.ends_with('/'))
}

/// What a file is, and its name.
fn kind(path: &str) -> Option<(&'static str, &str)> {
    let inside = |folder: &str, end: &str| {
        path.strip_prefix(folder)?.strip_suffix(end).filter(|name| !name.is_empty())
    };
    match path {
        PLUGIN | MANIFEST => Some(("metadata", path)),
        _ => inside("skills/", "/SKILL.md")
            .map(|name| ("skills", name))
            .or_else(|| inside(RULES, ".mdc").map(|name| ("rules", name)))
            .or_else(|| inside("knowledge/", "").map(|name| ("knowledge", name)))
            .or_else(|| inside("instructions/", "").map(|name| ("instructions", name))),
    }
}

pub fn slug(name: &str) -> String {
    let name = name.to_lowercase().replace(|c: char| !matches!(c, 'a'..='z' | '0'..='9' | '-'), "-");
    let parts: Vec<_> = name.split('-').filter(|part| !part.is_empty()).collect();
    let mut name = parts.join("-");
    name.truncate(80);
    if name.is_empty() { "item".into() } else { name }
}

fn file_name(name: &str) -> String {
    static DOTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.\.+").expect("a constant"));
    DOTS.replace_all(name.trim_start_matches(['/', '\\']), ".").chars().take(250).collect()
}

/// Text in YAML, quoted if it has to be.
fn scalar(text: &str) -> String {
    let plain = !text.contains(|c| ":#\n[]{},&*!|>'\"%@`?".contains(c));
    if plain { text.into() } else { Value::from(text).to_string() }
}

/// The lines of `name: value` between dashes at the start, and the rest.
fn front_matter(text: &str) -> (Map<String, Value>, &str) {
    let mut head = Map::new();
    let Some((lines, rest)) = text.strip_prefix("---").and_then(|text| text.split_once("\n---")) else {
        return (head, text);
    };
    for (name, value) in lines.lines().filter_map(|line| line.split_once(':')) {
        let value = value.trim();
        let inside = |quote: char| value.strip_prefix(quote).and_then(|value| value.strip_suffix(quote));
        let value = if value.starts_with(['[', '{', '"']) {
            serde_json::from_str(value).ok().or_else(|| inside('"').map(Value::from))
        } else {
            inside('\'').map(Value::from)
        }
        .unwrap_or_else(|| value.into());
        head.insert(name.trim().into(), value);
    }
    // Without the empty lines that follow.
    let content = rest.trim_start();
    let blank = rest[..rest.len() - content.len()].rfind('\n').map_or(0, |end| end + 1);
    (head, &rest[blank..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip(files: &[(&str, &str)]) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in files {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn sample() -> Value {
        json!({
            "schemaVersion": "1.0.0", "exportedAt": "2026-01-02T00:00:00.000Z",
            "metadata": {
                "name": "Web", "slug": "web", "description": "", "icon": "box", "color": "blue", "version": "1.0.0",
                "tags": ["a"],
            },
            "skills": [{ "name": "Code: Review", "content": "# Review", "scope": "workspace" }],
            "rules": [{ "name": "Style", "content": "Short", "filePatterns": ["*.ts"] }],
            "instructions": [{ "filename": "do.md", "content": "Do it" }],
            "knowledge": [{ "filename": "../a/b.md", "content": "Known" }],
        })
    }

    #[test]
    fn bundles_come_back_as_they_were() {
        for format in [JSON, ZIP] {
            let mut expected = sample();
            expected["format"] = format.into();
            assert_eq!(decode(&encode(&sample(), format).unwrap(), format).unwrap(), expected);
        }
    }

    #[test]
    fn those_of_others_are_read() {
        let file = zip(&[
            ("tools-main/README.md", "x"),
            ("tools-main/pack/skills/review/SKILL.md", "---\nname: \"Code: Review\"\nmodel: x\n---\n\n  Look\n"),
            ("tools-main/pack/skills/plain/SKILL.md", "Just text"),
            ("tools-main/pack/.cursor/rules/ts.mdc", "---\nglobs: [\"*.ts\"]\n---\nShort"),
            ("tools-main/pack/knowledge/a/b.md", "Known"),
            ("tools-main/pack/plugin.json", r#"{"name":"tools","description":null}"#),
        ]);
        let manifest = decode_repository(&file, "pack").unwrap();
        assert_eq!(manifest["metadata"]["name"], "tools");
        assert_eq!(
            manifest["skills"],
            json!([
                { "name": "Code: Review", "content": "  Look\n", "scope": "workspace" },
                { "name": "plain", "content": "Just text", "scope": "workspace" },
            ])
        );
        assert_eq!(manifest["rules"], json!([{ "name": "ts", "content": "Short", "filePatterns": ["*.ts"] }]));
        assert_eq!(manifest["knowledge"], json!([{ "filename": "a/b.md", "content": "Known" }]));
        assert!(decode_repository(&file, "").is_err());
        assert!(decode_repository(&file, "elsewhere").is_err());
    }

    #[test]
    fn what_unpacks_to_too_much_is_refused() {
        let file = zip(&[("knowledge/a", &"0".repeat(MAX_BUNDLE + 1))]);
        assert!(file.len() < MAX_BUNDLE / 100);
        assert_eq!(decode(&file, ZIP).unwrap_err(), "Bundle is too large");
        assert!(decode(b"PK", ZIP).is_err());
    }

    #[test]
    fn summaries_say_what_is_added() {
        let permissions = &summary(&sample())["permissions"];
        assert_eq!(
            permissions,
            &json!([
                "Add 1 knowledge file to your context",
                "Add 1 rule that auto-attach to matching files",
                "Add 1 skill to your AI",
            ])
        );
    }
}
