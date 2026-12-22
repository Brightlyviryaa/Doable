//! Gives every app the requests in `cases.json` and compares its answers with
//! those of the JavaScript servers it replaced, recorded in `expected.json`.

use std::{
    io::{Cursor, Read, Write},
    process::{Command, Stdio},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Value, json};

fn read(name: &str) -> Value {
    let path = format!("{}/tests/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Hides what differs from run to run: times, and files made by a library.
fn normal(answer: &str) -> Value {
    // So that a difference in a page can be read.
    let page = Regex::new(r"text/html;base64,([A-Za-z0-9+/=]+)").unwrap();
    let mut answer = page
        .replace_all(answer, |found: &regex::Captures| {
            let page = String::from_utf8(STANDARD.decode(&found[1]).unwrap()).unwrap();
            let page = Value::from(page).to_string();
            page[1..page.len() - 1].to_owned()
        })
        .into_owned();
    for (pattern, with) in [
        (r"(ui://[a-z-]+/[a-z-]+/)\d+", "$1<time>"),
        (r"base64,(?:JVBER|UEsD)[A-Za-z0-9+/=]+", "base64,<file>"),
        (r"[\d.]+ KB", "<size>"),
        (r"\d+ bytes", "<size>"),
        (r"<span>20\d\d</span>", "<year>"),
        // The original let text in a script end it.
        (r"\\\\u003c", "<"),
    ] {
        answer = Regex::new(pattern).unwrap().replace_all(&answer, with).into_owned();
    }
    serde_json::from_str(&answer).unwrap()
}

fn slides(file: Vec<u8>) -> Vec<String> {
    let mut file = zip::ZipArchive::new(Cursor::new(file)).unwrap();
    let mut slides = Vec::new();
    while let Ok(mut slide) = file.by_name(&format!("ppt/slides/slide{}.xml", slides.len() + 1)) {
        let mut xml = String::new();
        slide.read_to_string(&mut xml).unwrap();
        slides.push(xml);
    }
    slides
}

/// Compares the slides in an answer with those in `decks/<id>.pptx`.
fn check_slides(answer: &str) {
    let Some(found) = Regex::new("base64,(UEsD[A-Za-z0-9+/=]+)").unwrap().captures(answer) else { return };
    let id = &serde_json::from_str::<Value>(answer).unwrap()["id"];
    let old = std::fs::read(format!("{}/tests/decks/{id}.pptx", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let (old, new) = (slides(old), slides(STANDARD.decode(&found[1]).unwrap()));
    assert!(!old.is_empty());
    assert_eq!(old.len(), new.len());
    for (index, (old, new)) in old.iter().zip(&new).enumerate() {
        let tags = |xml: &str| xml.replace("><", ">\n<").lines().map(str::to_owned).collect::<Vec<_>>();
        let (old, new) = (tags(old), tags(new));
        let first = old.iter().zip(&new).position(|(old, new)| old != new);
        let around = |tags: &[String], at: usize| tags[at.saturating_sub(9)..(at + 2).min(tags.len())].join("");
        if let Some(at) = first {
            panic!("deck {id}, slide {}:\nwas {}\nnow {}", index + 1, around(&old, at), around(&new, at));
        }
        assert_eq!(old.len(), new.len(), "deck {id}, slide {}", index + 1);
    }
}

fn check(app: &str) {
    let (cases, expected) = (read("cases.json"), read("expected.json"));
    let cases = cases[app].as_array().unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_rigo-mcp"))
        .arg(app)
        .env_remove("GEMINI_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    let requests: String = cases
        .iter()
        .enumerate()
        .map(|(id, case)| {
            format!("{}\n", json!({ "jsonrpc": "2.0", "id": id, "method": case[0], "params": case[1] }))
        })
        .collect();
    // It answers while it reads.
    let writer = std::thread::spawn(move || input.write_all(requests.as_bytes()).unwrap());
    let output = server.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    if app == "presentation" {
        output.lines().for_each(check_slides);
    }
    let mut answers: Vec<_> = output.lines().map(normal).collect();
    answers.sort_by_key(|answer| answer["id"].as_u64());
    assert_eq!(answers.len(), cases.len());
    let mut differences = 0;
    for ((answer, expected), case) in answers.iter().zip(expected[app].as_array().unwrap()).zip(cases) {
        let expected = &normal(&expected.to_string());
        if answer == expected {
            continue;
        }
        differences += 1;
        let (answer, expected) = (format!("{answer:#}"), format!("{expected:#}"));
        println!("{}", case.to_string().chars().take(200).collect::<String>());
        let split = |text: &str| text.replace("\\n", "\n").lines().map(str::to_owned).collect::<Vec<_>>();
        for (answer, expected) in split(&answer).iter().zip(&split(&expected)).filter(|(a, b)| a != b).take(12) {
            println!("  was: {expected}\n  now: {answer}");
        }
    }
    assert_eq!(differences, 0, "{app}");
}

#[test]
fn presentation() {
    check("presentation");
}

#[test]
fn markdown() {
    check("markdown");
}

#[test]
fn spreadsheet() {
    check("spreadsheet");
}

#[test]
fn image() {
    check("image");
}

/// Needs Chrome.
#[test]
fn pdf() {
    check("pdf");
}
