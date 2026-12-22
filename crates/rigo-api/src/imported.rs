//! What a project that comes from somewhere else needs to work here.

use std::{path::Path, sync::LazyLock};

use regex::Regex;

use crate::{
    files::{self, Files},
    limits::{MAX_SEARCHED, MAX_SEARCHED_FILES},
};

static SUPABASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"@supabase/supabase-js|\b(VITE|NEXT_PUBLIC)_SUPABASE_[A-Z_]+|\bSUPABASE_(URL|ANON_KEY|SERVICE_ROLE_KEY|PUBLISHABLE_KEY)\b|\bcreateClient\s*\(",
    )
    .expect("a valid pattern")
});

/// Whether it keeps its data at Supabase. This waits for the disk.
pub fn uses_supabase(project: &Path) -> bool {
    let skip = |name: &str| name == "node_modules" || name.starts_with('.');
    let relevant = |name: &str| {
        let name = name.rsplit('/').next().unwrap_or(name);
        let known = [".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".env", ".example"];
        name == "package.json"
            || [".env", ".env.local", ".env.example", ".env.development"].contains(&name)
            || (!name.starts_with('.') && known.iter().any(|end| name.ends_with(end)))
    };
    Files::of(project, skip)
        .filter(|file| relevant(&file.name) && file.size <= MAX_SEARCHED)
        .take(MAX_SEARCHED_FILES)
        .any(|file| files::read(&file.path).is_some_and(|text| SUPABASE.is_match(&text)))
}

const TEXT: &str = r#"(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)'|`((?:[^`\\]|\\.)*)`)"#;

static DIRECT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?s)\bsystem\s*:\s*{TEXT}")).expect("a valid pattern"));
static NAMED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bsystem\s*:\s*([A-Za-z_$][\w$]*)").expect("a valid pattern"));

/// What a chatbot was told to be, in the code of its route. Here, requests to
/// that route do not reach this code, so it has to be known in another way.
pub fn persona(project: &Path) -> Option<String> {
    let names = ["src/routes/api/chat.ts", "src/routes/api/chat.tsx", "src/routes/api.chat.ts",
        "src/routes/api.chat.tsx", "app/api/chat/route.ts", "app/api/chat/route.tsx"];
    names.iter().find_map(|name| {
        let path = files::inside(project, name)?;
        let small = path.metadata().is_ok_and(|about| about.is_file() && about.len() <= MAX_SEARCHED);
        find_persona(&files::read(&path).filter(|_| small)?)
    })
}

fn find_persona(code: &str) -> Option<String> {
    let read = |pattern: &Regex| {
        let found = pattern.captures(code)?;
        let text = (1..=3).find_map(|index| found.get(index))?;
        // More than this is not meant to be one.
        Some(unescape(text.as_str())).filter(|text| !text.trim().is_empty() && text.len() <= 8 * 1024)
    };
    read(&DIRECT).or_else(|| {
        let name = regex::escape(&NAMED.captures(code)?[1]);
        let end = if name.ends_with('$') { "" } else { r"\b" };
        read(&Regex::new(&format!(r"(?s)\b(?:const|let|var)\s+{name}{end}\s*(?::\s*[^=]+)?=\s*{TEXT}")).ok()?)
    })
}

fn unescape(text: &str) -> String {
    let mut new = String::with_capacity(text.len());
    let mut signs = text.chars();
    while let Some(sign) = signs.next() {
        if sign != '\\' {
            new.push(sign);
            continue;
        }
        match signs.next() {
            Some('n') => new.push('\n'),
            Some('r') => new.push('\r'),
            Some('t') => new.push('\t'),
            Some(sign @ ('"' | '\'' | '`' | '\\')) => new.push(sign),
            other => {
                new.push('\\');
                new.extend(other);
            }
        }
    }
    new
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personas_are_found_in_code() {
        for (code, persona) in [
            (r#"streamText({ model: m("x"), system: "You are Ember, at Ember & Oak.", messages })"#, Some("You are Ember, at Ember & Oak.")),
            ("streamText({ system: 'You help.' })", Some("You help.")),
            ("streamText({ system: `Ember.\nBe warm.` })", Some("Ember.\nBe warm.")),
            ("const P: string = `Ember.\nLatte $5`;\nstreamText({ system: P, messages })", Some("Ember.\nLatte $5")),
            ("const $p$ = 'Ember'; streamText({ system: $p$ })", Some("Ember")),
            (r#"streamText({ system: "a\nb\t\"c\" d\\to\\e" })"#, Some("a\nb\t\"c\" d\\to\\e")),
            ("streamText({ system: build(input), messages })", None),
            ("streamText({ model: m, messages })", None),
            ("streamText({ system: '' })", None),
            ("streamText({ system: null })", None),
        ] {
            assert_eq!(find_persona(code).as_deref(), persona, "{code}");
        }
        assert!(find_persona(&format!("system: '{}'", "a".repeat(9 * 1024))).is_none());
    }

    #[test]
    fn projects_are_searched() {
        let folder = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| files::write(folder.path(), name, text).unwrap();
        write("node_modules/x.js", "createClient()");
        write("readme.md", "SUPABASE_URL");
        write("app/api/chat/route.ts", "x({ system: 'second' })");
        assert!(!uses_supabase(folder.path()));
        assert_eq!(persona(folder.path()).unwrap(), "second");
        write("src/routes/api/chat.ts", "x({ system: 'first' })");
        assert_eq!(persona(folder.path()).unwrap(), "first");
        write(".env.example", "VITE_SUPABASE_URL=");
        assert!(uses_supabase(folder.path()));
    }
}
