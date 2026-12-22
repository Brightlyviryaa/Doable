//! What apps and the AI may ask of the database of an app. The rules of its
//! tables keep the rows of people apart; this keeps out what goes around them.

use std::sync::LazyLock;

use regex::Regex;

use super::list;

/// Statements with nothing in their texts, and without comments, each with how
/// it was written.
fn split(sql: &str) -> Vec<(String, &str)> {
    let bytes = sql.as_bytes();
    let (mut all, mut one) = (Vec::new(), Vec::new());
    let (mut at, mut start) = (0, 0);
    while let Some(&byte) = bytes.get(at) {
        let rest = &bytes[at..];
        let word = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_' || !byte.is_ascii();
        at += match byte {
            b'\'' => {
                // In `E'...'`, a backslash keeps the next character from ending it.
                let escapes = matches!(one.last(), Some(b'e' | b'E')) && !one.iter().rev().nth(1).is_some_and(word);
                one.extend(b"''");
                quoted(rest, b'\'', escapes)
            }
            b'"' => {
                let end = quoted(rest, b'"', false);
                one.extend(&rest[..end]);
                end
            }
            b'$' if !one.last().is_some_and(word) => match dollars(rest) {
                Some(end) => {
                    one.extend(b"''");
                    end
                }
                None => {
                    one.push(byte);
                    1
                }
            },
            b'-' if rest.starts_with(b"--") => rest.iter().position(|byte| matches!(byte, b'\n' | b'\r')).unwrap_or(rest.len()),
            b'/' if rest.starts_with(b"/*") => {
                one.push(b' ');
                comment(rest)
            }
            b';' => {
                all.push((std::mem::take(&mut one), &sql[start..at]));
                start = at + 1;
                1
            }
            _ => {
                one.push(byte);
                1
            }
        };
    }
    all.push((one, &sql[start..]));
    // Only whole characters were left out.
    let all = all.into_iter().map(|(one, whole)| (String::from_utf8_lossy(&one).trim().to_owned(), whole));
    all.filter(|(one, _)| !one.is_empty()).collect()
}

/// How long something in quotes is. Two of them stand for one.
fn quoted(text: &[u8], quote: u8, escapes: bool) -> usize {
    let mut at = 1;
    while let Some(&byte) = text.get(at) {
        let next = text.get(at + 1);
        match byte {
            b'\\' if escapes => at += 2,
            _ if byte == quote && next == Some(&quote) => at += 2,
            _ if byte == quote => return at + 1,
            _ => at += 1,
        }
    }
    text.len()
}

/// How long `$name$ ... $name$` is.
fn dollars(text: &[u8]) -> Option<usize> {
    let name = text[1..].iter().position(|byte| *byte == b'$')? + 2;
    let known = |byte: &u8| byte.is_ascii_alphanumeric() || *byte == b'_' || !byte.is_ascii();
    // `$1$` is not one: that is a value.
    if text[1].is_ascii_digit() || !text[1..name - 1].iter().all(known) {
        return None;
    }
    let end = text[name..].windows(name).position(|part| *part == text[..name])?;
    Some(name + end + name)
}

/// How long a comment is. There can be others in it.
fn comment(text: &[u8]) -> usize {
    let (mut at, mut depth) = (2, 1);
    while depth > 0 && at < text.len() {
        match &text[at..] {
            [b'/', b'*', ..] => (at, depth) = (at + 2, depth + 1),
            [b'*', b'/', ..] => (at, depth) = (at + 2, depth - 1),
            _ => at += 1,
        }
    }
    at.min(text.len())
}

/// What a statement does: its first word, or the one after what `WITH` names.
fn command(statement: &str) -> String {
    let first = word(statement);
    if first != "WITH" {
        return first;
    }
    main(&statement[4..]).map(word).unwrap_or(first)
}

fn word(text: &str) -> String {
    let text = text.trim_start();
    let end = text.find(|letter: char| !letter.is_ascii_alphanumeric() && letter != '_').unwrap_or(text.len());
    text[..end].to_uppercase()
}

fn after_word<'a>(text: &'a str, wanted: &str) -> Option<&'a str> {
    (word(text) == wanted).then(|| &text.trim_start()[wanted.len()..])
}

/// What comes after something in parentheses. Texts are empty here, names in
/// quotes are not.
fn after_group(text: &str) -> Option<&str> {
    let text = text.trim_start();
    let bytes = text.strip_prefix('(')?.as_bytes();
    let (mut at, mut depth) = (0, 1);
    while depth > 0 {
        at += match bytes.get(at)? {
            b'"' => quoted(&bytes[at..], b'"', false),
            b'(' => {
                depth += 1;
                1
            }
            b')' => {
                depth -= 1;
                1
            }
            _ => 1,
        };
    }
    text.get(at + 1..)
}

/// The statement after `WITH a AS (...), b (c) AS (...)`.
fn main(text: &str) -> Option<&str> {
    let mut text = after_word(text, "RECURSIVE").unwrap_or(text);
    loop {
        text = text.trim_start();
        let name = match text.as_bytes().first()? {
            b'"' => quoted(text.as_bytes(), b'"', false),
            _ => text.find(|letter: char| !letter.is_alphanumeric() && letter != '_' && letter != '$')?,
        };
        text = text.get(name..).filter(|_| name > 0)?;
        text = after_group(text).unwrap_or(text);
        text = after_word(text, "AS")?;
        text = after_word(text, "NOT").unwrap_or(text);
        text = after_word(text, "MATERIALIZED").unwrap_or(text);
        text = after_group(text)?.trim_start();
        match text.strip_prefix(',') {
            Some(next) => text = next,
            None => return Some(text),
        }
    }
}

/// Never allowed, and what is said about it.
static NEVER: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    let rules = [
        (r"^ATTACH\b", "ATTACH"),
        (r"^LOAD\b", "LOAD"),
        (r"^ALTER SYSTEM\b", "ALTER SYSTEM"),
        (r"^SET (SESSION |LOCAL )?ROLE\b", "SET ROLE"),
        (r"^SET (SESSION |LOCAL )?SESSION AUTHORIZATION\b", "SET SESSION AUTHORIZATION"),
        (r"^RESET ALL\b", "RESET ALL"),
        (r"^DISCARD ALL\b", "DISCARD ALL"),
        (r"^COPY\b.*\b(FROM|TO) PROGRAM\b", "COPY with a program"),
        (r"^COPY\b.*\bFROM STDIN\b", "COPY FROM STDIN"),
        (r"^CREATE (TEMP |TEMPORARY )?FOREIGN\b", "CREATE FOREIGN"),
        (r"^(CREATE|ALTER) (ROLE|USER)\b.*\b(BYPASSRLS|SUPERUSER)\b", "A role with BYPASSRLS or SUPERUSER"),
        (r"\bPG_READ_SERVER_FILES\b", "pg_read_server_files"),
        (r"\bPG_LS_DIR\b", "pg_ls_dir"),
    ];
    rules.map(|(rule, name)| (Regex::new(rule).expect("a rule"), name)).into()
});
static EXTENSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^CREATE EXTENSION (?:IF NOT EXISTS )?"?([A-Z0-9_-]+)"?"#).expect("a rule"));

fn forbidden(statement: &str) -> Option<String> {
    let first = statement.chars().next()?;
    if !first.is_ascii() {
        return Some("A statement cannot begin with a letter that only looks like another".into());
    }
    if first == '\\' {
        return Some("Commands of psql are not allowed".into());
    }
    let words = statement.split_whitespace().collect::<Vec<_>>().join(" ").to_uppercase();
    if words.starts_with("CREATE EXTENSION") {
        let known = list("DOABLE_APP_DB_EXTENSION_ALLOWLIST", "pgcrypto,pg_trgm,uuid-ossp,vector");
        let name = EXTENSION.captures(&words).map(|found| found[1].to_lowercase())?;
        return (!known.contains(&name)).then(|| format!("The extension \"{name}\" is not allowed, only {}", known.join(", ")));
    }
    let (_, name) = NEVER.iter().find(|(rule, _)| rule.is_match(&words))?;
    Some(format!("{name} is not allowed"))
}

/// One statement about rows, and whether it only reads them.
pub fn query(sql: &str) -> Result<(&str, bool), String> {
    let all = split(sql);
    let [(statement, whole)] = &all[..] else {
        return Err(if all.is_empty() { "Empty SQL".into() } else { format!("There can be one statement in a query, not {}", all.len()) });
    };
    if let Some(why) = forbidden(statement) {
        return Err(why);
    }
    match &*command(statement) {
        "SELECT" => Ok((whole, true)),
        "INSERT" | "UPDATE" | "DELETE" => Ok((whole, false)),
        other => Err(format!("Statement type \"{other}\" is not allowed in a query")),
    }
}

/// Statements that can also change the tables.
pub fn exec(sql: &str) -> Result<(), String> {
    const ALLOWED: [&str; 18] = [
        "SELECT", "INSERT", "UPDATE", "DELETE", "CREATE", "ALTER", "DROP", "TRUNCATE", "COMMENT", "BEGIN", "COMMIT", "ROLLBACK",
        "SAVEPOINT", "SET", "RESET", "GRANT", "REVOKE", "WITH",
    ];
    let all = split(sql);
    if all.is_empty() {
        return Err("Empty SQL".into());
    }
    for (statement, _) in &all {
        if let Some(why) = forbidden(statement) {
            return Err(why);
        }
        let command = command(statement);
        if !command.is_empty() && !ALLOWED.contains(&&*command) {
            return Err(format!("Statement type \"{command}\" is not allowed"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_is_one_statement_about_rows() {
        for reads in [
            "SELECT 1", " select ';' ; ", "SELECT $$;$$", "SELECT $a$ ; $$ $a$", "/* ; /* ; */ ; */ SELECT 1 -- ;", "SELECT \"a;b\"",
            "SELECT E'\\';' ", "WITH a AS (SELECT ')') SELECT * FROM a", "SELECT 'it''s; ok'", "SELECT $1",
            "WITH RECURSIVE a(b) AS NOT MATERIALIZED (SELECT 1), \"c)\" AS (SELECT 2) SELECT 1", "SELECT '\u{e9};'",
        ] {
            assert!(query(reads).unwrap().1, "{reads}");
        }
        for writes in ["INSERT INTO a VALUES (1)", "with a as (select 1) update b set c = 1", "DELETE FROM a", "WITH insert AS (SELECT 1) DELETE FROM a"] {
            assert!(!query(writes).unwrap().1, "{writes}");
        }
        assert_eq!(query(";SELECT ';' -- é;\n; -- b"), Ok(("SELECT ';' -- é;\n", true)));
        for wrong in [
            "", " ; -- a", "SELECT 1; DROP TABLE a", "DROP TABLE a", "SELECT E'\\''; DROP TABLE a; --'", "DO $$ $$", "SET ROLE postgres",
            "\\copy a", "ЅELECT 1", "WITH a AS (SELECT 1) CREATE TABLE b()", "EXPLAIN SELECT 1", "COPY a TO STDOUT", "SELECT 'a\\'; DROP TABLE a; --'",
            "SELECT pg_ls_dir('/')", "VALUES (1)", "WITH", "WITH a", "WITH a AS (SELECT 1", "SELECT $1$;$1$",
        ] {
            assert!(query(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn others_cannot_be_taken_for_the_owner() {
        for right in [
            "CREATE TABLE a(); ALTER TABLE a ENABLE ROW LEVEL SECURITY; GRANT ALL ON a TO doable_app",
            "CREATE EXTENSION IF NOT EXISTS \"uuid-ossp\"; create extension vector", "SET search_path = public",
            "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT 1; $$; COMMENT ON TABLE a IS 'SET ROLE x'",
        ] {
            assert_eq!(exec(right), Ok(()), "{right}");
        }
        for wrong in [
            "SELECT 1; SET LOCAL ROLE postgres", "set  session\nrole x", "SET SESSION AUTHORIZATION x", "RESET ALL", "DISCARD ALL",
            "ALTER SYSTEM SET a = 1", "LOAD 'a'", "COPY a FROM PROGRAM 'ls'", "COPY a TO /**/ PROGRAM 'ls'", "COPY a FROM STDIN",
            "CREATE EXTENSION dblink", "CREATE EXTENSION IF NOT EXISTS \"file_fdw\"", "CREATE ROLE a BYPASSRLS", "CREATE USER a SUPERUSER",
            "ALTER ROLE doable_app BYPASSRLS", "CREATE FOREIGN TABLE a()", "VACUUM", "LISTEN a", "",
        ] {
            assert!(exec(wrong).is_err(), "{wrong}");
        }
    }
}
