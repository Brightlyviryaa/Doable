//! Looks for security problems in the files of a project.

use std::{collections::BTreeSet, path::Path, sync::LazyLock};

use regex::Regex;
use serde_json::{Value, json};
use tokio::task::spawn_blocking;

use crate::{
    files::{self, Files},
    limits::{MAX_FINDINGS, MAX_SCANNED_FILE, MAX_SCANNED_FILES, PACKAGES_TIMEOUT},
    run::run,
};

struct Pattern {
    name: &'static str,
    regex: &'static str,
    severity: &'static str,
    description: &'static str,
    fix: &'static str,
}

const SECRETS: [Pattern; 12] = [
    Pattern {
        name: "AWS Access Key",
        regex: r#"AKIA[0-9A-Z]{16}"#,
        severity: "critical",
        description: "AWS access key ID found in source code. This could allow unauthorized access to AWS resources.",
        fix: "Move the AWS key to environment variables. Use AWS_ACCESS_KEY_ID env var instead.",
    },
    Pattern {
        name: "AWS Secret Key",
        regex: r#"(?i)(?:aws_secret_access_key|aws_secret)\s*[=:]\s*['"][A-Za-z0-9/+=]{40}['"]"#,
        severity: "critical",
        description: "AWS secret access key found in source code.",
        fix: "Move the AWS secret to environment variables. Use AWS_SECRET_ACCESS_KEY env var instead.",
    },
    Pattern {
        name: "Private Key",
        regex: r#"-----BEGIN\s+(RSA|EC|DSA|OPENSSH|PGP)?\s*PRIVATE KEY-----"#,
        severity: "critical",
        description: "Private key found in source code. This is a severe security risk.",
        fix: "Remove the private key from source code. Store it securely and reference via file path in env vars.",
    },
    Pattern {
        name: "Generic API Key",
        regex: r#"(?i)(?:api[_-]?key|apikey|api[_-]?secret)\s*[=:]\s*['"][a-zA-Z0-9_\-]{20,}['"]"#,
        severity: "high",
        description: "Hardcoded API key detected. API keys should be stored in environment variables.",
        fix: "Move the API key to a .env file and access via process.env. Add the key name to .env.example.",
    },
    Pattern {
        name: "Secret/Token Assignment",
        regex: r#"(?i)(?:secret|token|password|passwd|pwd)\s*[=:]\s*['"][a-zA-Z0-9_\-!@#$%^&*]{8,}['"]"#,
        severity: "high",
        description: "Hardcoded secret or token detected in source code.",
        fix: "Move the secret to environment variables. Never commit secrets to version control.",
    },
    Pattern {
        name: "Database URL",
        regex: r#"(?i)(?:postgres(?:ql)?|mysql|mongodb(?:\+srv)?|redis)://[^\s'"]+:[^\s'"]+@[^\s'"]+"#,
        severity: "high",
        description: "Database connection string with credentials found in source code.",
        fix: "Move the database URL to DATABASE_URL environment variable.",
    },
    Pattern {
        name: "JWT Secret",
        regex: r#"(?i)(?:jwt[_-]?secret|jwt[_-]?key)\s*[=:]\s*['"][a-zA-Z0-9_\-!@#$%^&*]{8,}['"]"#,
        severity: "high",
        description: "Hardcoded JWT secret found. This could allow token forgery.",
        fix: "Move the JWT secret to JWT_SECRET environment variable.",
    },
    Pattern {
        name: "Stripe Key",
        regex: r#"(?:sk|pk)_(?:live|test)_[a-zA-Z0-9]{20,}"#,
        severity: "high",
        description: "Stripe API key found in source code.",
        fix: "Move the Stripe key to STRIPE_SECRET_KEY or STRIPE_PUBLISHABLE_KEY environment variables.",
    },
    Pattern {
        name: "GitHub Token",
        regex: r#"gh[pousr]_[A-Za-z0-9_]{36,}"#,
        severity: "high",
        description: "GitHub personal access token found in source code.",
        fix: "Move the GitHub token to an environment variable (e.g., GITHUB_TOKEN).",
    },
    Pattern {
        name: "Slack Token",
        regex: r#"xox[baprs]-[0-9]{10,}-[a-zA-Z0-9-]+"#,
        severity: "high",
        description: "Slack API token found in source code.",
        fix: "Move the Slack token to an environment variable.",
    },
    Pattern {
        name: "SendGrid API Key",
        regex: r#"SG\.[a-zA-Z0-9_-]{22}\.[a-zA-Z0-9_-]{43}"#,
        severity: "high",
        description: "SendGrid API key found in source code.",
        fix: "Move the SendGrid key to SENDGRID_API_KEY environment variable.",
    },
    Pattern {
        name: "Hardcoded Password",
        regex: r#"(?i)(?:password|passwd|pwd)\s*[=:]\s*['"][^'"]{4,}['"]"#,
        severity: "medium",
        description: "Potential hardcoded password detected.",
        fix: "Move passwords to environment variables or use a secrets manager.",
    },
];

const INSECURE_URL: &str = "Insecure HTTP URL";

const CODE: [Pattern; 8] = [
    Pattern {
        name: "eval() usage",
        regex: r#"\beval\s*\("#,
        severity: "high",
        description: "eval() executes arbitrary code and is a major security risk. It can lead to code injection attacks.",
        fix: "Replace eval() with JSON.parse() for JSON data, or use Function constructor for dynamic code (with extreme caution).",
    },
    Pattern {
        name: "innerHTML assignment",
        regex: r#"\.innerHTML\s*="#,
        severity: "medium",
        description: "Setting innerHTML directly can lead to XSS (Cross-Site Scripting) attacks if the content is user-controlled.",
        fix: "Use textContent for plain text, or use a sanitization library (e.g., DOMPurify) before setting innerHTML.",
    },
    Pattern {
        name: "document.write()",
        regex: r#"document\.write\s*\("#,
        severity: "medium",
        description: "document.write() can be exploited for XSS attacks and causes performance issues.",
        fix: "Use DOM manipulation methods (createElement, appendChild) instead of document.write().",
    },
    Pattern {
        name: "SQL injection pattern",
        regex: r#"(?:query|execute|sql)\s*\(\s*[`'"].*\$\{"#,
        severity: "high",
        description: "Potential SQL injection: string interpolation used in a database query.",
        fix: "Use parameterized queries or prepared statements instead of string interpolation in SQL.",
    },
    Pattern {
        name: "Insecure HTTP URL",
        regex: r#"['"]http://[^'"]+['"]"#,
        severity: "low",
        description: "Non-HTTPS URL found. Data transmitted over HTTP is not encrypted.",
        fix: "Use HTTPS URLs for all external resources and API endpoints.",
    },
    Pattern {
        name: "Disabled security check",
        regex: r#"(?i)(?:verify|validate|check|secure)\s*[=:]\s*false"#,
        severity: "medium",
        description: "Security check appears to be disabled.",
        fix: "Review whether this security check should be enabled. Never disable security checks in production.",
    },
    Pattern {
        name: "Console.log with sensitive data",
        regex: r#"(?i)console\.log\s*\(.*(?:password|secret|token|key|credential)"#,
        severity: "medium",
        description: "Sensitive data may be logged to console, which could expose it in production logs.",
        fix: "Remove console.log statements containing sensitive data, or use a proper logging library with redaction.",
    },
    Pattern {
        name: "Unsafe regex (ReDoS)",
        regex: r#"new RegExp\s*\([^)]*\+"#,
        severity: "low",
        description: "Dynamic regex construction could be vulnerable to ReDoS (Regular Expression Denial of Service).",
        fix: "Validate and sanitize user input before using it in regular expressions, or use static regex patterns.",
    },
];

static REGEXES: LazyLock<[Vec<Regex>; 2]> = LazyLock::new(|| {
    [&SECRETS[..], &CODE[..]]
        .map(|patterns| patterns.iter().map(|pattern| Regex::new(pattern.regex).expect("a constant")).collect())
});

pub struct Found {
    /// With the names of the columns they are kept in.
    pub problems: Vec<Value>,
    pub files: usize,
}

pub async fn scan(project: &Path) -> Result<Found, String> {
    let root = project.to_owned();
    let (packages, code) = tokio::join!(packages(project), spawn_blocking(move || code(&root)));
    let mut found = code.map_err(|error| error.to_string())?;
    found.problems.splice(0..0, packages);
    found.problems.truncate(MAX_FINDINGS);
    Ok(found)
}

fn is_left_out(folder: &str) -> bool {
    const FOLDERS: [&str; 9] =
        ["node_modules", ".git", "dist", "build", ".next", ".turbo", ".cache", "coverage", "__pycache__"];
    FOLDERS.contains(&folder)
}

fn code(root: &Path) -> Found {
    let (mut secrets, mut problems, mut count) = (Vec::new(), Vec::new(), 0);
    for file in Files::of(root, is_left_out) {
        let name = file.name.rsplit('/').next().unwrap_or_default().to_lowercase();
        let end = name.rsplit_once('.').filter(|(start, _)| !start.is_empty()).map_or("", |(_, end)| end);
        let is_code = matches!(end, "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs");
        let is_text = matches!(
            end,
            "json" | "env" | "yaml" | "yml" | "toml" | "html" | "css" | "scss" | "vue" | "svelte"
        );
        if !is_code && !is_text && !matches!(name.as_str(), ".env" | ".env.local") {
            continue;
        }
        if count == MAX_SCANNED_FILES || secrets.len() + problems.len() >= MAX_FINDINGS {
            break;
        }
        count += 1;
        if file.size > MAX_SCANNED_FILE {
            continue;
        }
        let Some(text) = files::read(&file.path) else { continue };
        for (pattern, regex) in SECRETS.iter().zip(&REGEXES[0]) {
            // One of a kind is enough to look at the file.
            let line = lines(&text, true).find(|(_, line)| regex.is_match(line));
            if let Some((number, line)) = line {
                let line = regex.replace_all(line, |found: &regex::Captures| hidden(&found[0]));
                secrets.push(problem(pattern, "secret", &format!("{} detected", pattern.name), &file.name, number, &line));
            }
        }
        if !is_code {
            continue;
        }
        for (pattern, regex) in CODE.iter().zip(&REGEXES[1]) {
            for (number, line) in lines(&text, false) {
                let mut found = regex.find_iter(line);
                let bad = if pattern.name == INSECURE_URL { found.any(|url| !is_local(url.as_str())) } else { found.next().is_some() };
                if bad {
                    problems.push(problem(pattern, "code-quality", pattern.name, &file.name, number, line));
                }
            }
        }
    }
    secrets.append(&mut problems);
    Found { problems: secrets, files: count }
}

/// With their numbers, without those that are comments.
fn lines(text: &str, hash: bool) -> impl Iterator<Item = (usize, &str)> {
    let is_comment = move |line: &str| line.starts_with("//") || line.starts_with('*') || hash && line.starts_with('#');
    text.split('\n').enumerate().map(|(index, line)| (index + 1, line)).filter(move |(_, line)| !is_comment(line.trim_start()))
}

fn is_local(url: &str) -> bool {
    let host = &url["'http://".len()..];
    ["localhost", "127.0.0.1", "0.0.0.0"].iter().any(|local| host.starts_with(local))
}

/// Enough to recognize a secret, since everyone in the project sees this.
fn hidden(secret: &str) -> String {
    let start = secret.find(['\'', '"']).map_or(0, |quote| quote + 1);
    let shown = if secret.len() - start > 12 { 4 } else { 0 };
    let end = secret[start..].char_indices().nth(shown).map_or(secret.len(), |(index, _)| start + index);
    format!("{}…{}", &secret[..end], if start > 0 { &secret[secret.len() - 1..] } else { "" })
}

fn problem(pattern: &Pattern, category: &str, title: &str, file: &str, number: usize, line: &str) -> Value {
    json!({
        "severity": pattern.severity, "category": category, "title": title, "description": pattern.description,
        "file_path": file, "line_number": number, "code_snippet": line.trim().chars().take(120).collect::<String>(),
        "fix_suggestion": pattern.fix,
    })
}

/// Known problems of the packages it uses, as npm says, or without its answer
/// a few that are easy to see.
async fn packages(root: &Path) -> Vec<Value> {
    let path = root.join("package.json");
    let about = spawn_blocking(move || files::read(&path).and_then(|text| serde_json::from_str::<Value>(&text).ok())).await;
    let Ok(Some(about)) = about else { return Vec::new() };
    let registry = std::env::var("NPM_CONFIG_REGISTRY").unwrap_or_else(|_| "https://registry.npmjs.org/".into());
    // The project may not choose whom npm asks.
    let args = ["audit", "--json", "--registry", &registry];
    // npm says that it failed when there are problems.
    let answer = run(root, "npm", &args, PACKAGES_TIMEOUT).await.ok();
    let answer = answer.and_then(|output| serde_json::from_slice::<Value>(&output.out).ok());
    match answer.as_ref().and_then(|answer| answer["vulnerabilities"].as_object()) {
        Some(problems) => problems.iter().map(|(name, problem)| known(name, problem)).collect(),
        None => old(&about),
    }
}

fn known(name: &str, problem: &Value) -> Value {
    let cause = &problem["via"][0];
    let title = cause["title"].as_str().map_or_else(|| format!("Vulnerability in {name}"), str::to_owned);
    let mut description = format!("Vulnerability found in {name}@{}.", problem["range"].as_str().unwrap_or("unknown"));
    if let Some(url) = cause["url"].as_str() {
        description += &format!(" More info: {url}");
    }
    let severity = match problem["severity"].as_str().unwrap_or_default() {
        severity @ ("critical" | "high" | "low") => severity,
        "info" => "low",
        _ => "medium",
    };
    let fix = match &problem["fixAvailable"] {
        Value::Null | Value::Bool(false) => "No automatic fix available. Consider finding an alternative package.".into(),
        _ => format!("Run `npm audit fix` or update {name} to a patched version."),
    };
    json!({
        "severity": severity, "category": "dependency", "title": format!("{title} ({name})"),
        "description": description, "file_path": "package.json", "fix_suggestion": fix,
    })
}

fn old(about: &Value) -> Vec<Value> {
    static MAJOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)\.").expect("a constant"));
    const SAFE: [(&str, u64, &str, &str); 4] = [
        ("lodash", 4, "Prototype Pollution", "high"),
        ("axios", 1, "Server-Side Request Forgery", "high"),
        ("jsonwebtoken", 9, "Unrestricted Key Type", "high"),
        ("express", 4, "Various security fixes", "medium"),
    ];
    let used = ["dependencies", "devDependencies"].iter().filter_map(|kind| about[kind].as_object()).flatten();
    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for (name, version) in used {
        let Some((_, safe, title, severity)) = SAFE.iter().find(|(known, ..)| known == name) else { continue };
        let version = version.as_str().unwrap_or_default();
        let major = MAJOR.captures(version).and_then(|found| found[1].parse::<u64>().ok());
        if major.is_none_or(|major| major >= *safe) || !seen.insert(name) {
            continue;
        }
        problems.push(json!({
            "severity": severity, "category": "dependency", "title": format!("{title} ({name}@{version})"),
            "description": format!(
                "{name}@{version} may contain known vulnerabilities. Consider updating to the latest version."
            ),
            "file_path": "package.json",
            "fix_suggestion": format!("Update {name} to the latest version: npm install {name}@latest"),
        }));
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_not_repeated() {
        for (secret, shown) in [
            ("password = 'hunter2hunter2'", "password = 'hunt…'"),
            ("pwd: \"abcd\"", "pwd: \"…\""),
            ("AKIAABCDEFGHIJKLMNOP", "AKIA…"),
        ] {
            assert_eq!(hidden(secret), shown);
        }
    }

    #[test]
    fn what_npm_says() {
        let problem = known("x", &json!({
            "severity": "moderate", "range": "<2", "fixAvailable": { "name": "x" },
            "via": [{ "title": "Bad", "url": "https://a.example" }],
        }));
        assert_eq!((&problem["title"], &problem["severity"]), (&json!("Bad (x)"), &json!("medium")));
        assert_eq!(problem["description"], "Vulnerability found in x@<2. More info: https://a.example");
        let problem = known("y", &json!({ "severity": "high", "via": ["x"], "fixAvailable": false }));
        assert_eq!(problem["title"], "Vulnerability in y (y)");
        assert!(problem["fix_suggestion"].as_str().unwrap().starts_with("No automatic"));
    }
}
