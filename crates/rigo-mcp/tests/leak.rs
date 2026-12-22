//! Nothing may pile up: neither memory over many documents, nor Chrome
//! processes and their folders once the server is gone.
#![cfg(target_os = "linux")]

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tempfile::TempDir;

struct Server {
    process: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    folder: TempDir,
}

impl Server {
    fn start(app: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let mut process = Command::new(env!("CARGO_BIN_EXE_rigo-mcp"))
            .arg(app)
            .env("TMPDIR", folder.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = process.stdin.take();
        let output = BufReader::new(process.stdout.take().unwrap());
        Self { process, input, output, folder }
    }

    fn call(&mut self, tool: &str, args: Value) -> Value {
        let params = json!({ "name": tool, "arguments": args });
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
        writeln!(self.input.as_mut().unwrap(), "{request}").unwrap();
        let mut answer = String::new();
        self.output.read_line(&mut answer).unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_ne!(answer["result"]["isError"], true, "{answer}");
        answer
    }

    fn resident_kb(&self) -> u64 {
        let status = fs::read_to_string(format!("/proc/{}/status", self.process.id())).unwrap();
        let line = status.lines().find(|line| line.starts_with("VmRSS")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }

    /// Programs started with this server's folder: Chrome and its helpers.
    fn chromes(folder: &Path) -> usize {
        let folder = folder.to_str().unwrap().as_bytes();
        fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .filter_map(|entry| fs::read(entry.path().join("cmdline")).ok())
            .filter(|line| line.windows(folder.len()).any(|part| part == folder))
            .count()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(15), "{what}");
        sleep(Duration::from_millis(50));
    }
}

fn stays_flat(app: &str, tool: &str, args: &Value) {
    let mut server = Server::start(app);
    let mut round = || {
        for _ in 0..12 {
            server.call(tool, args.clone());
        }
        server.resident_kb()
    };
    let warm = (0..3).map(|_| round()).max().unwrap();
    let last = (0..6).map(|_| round()).last().unwrap();
    println!("{app}: {warm} kB, then {last} kB");
    assert!(last < warm + warm / 10 + 1024, "{app} grew from {warm} kB to {last} kB");
}

#[test]
fn markdown_leaves_no_memory_behind() {
    let content = "## Title\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n- item **bold** `code`\n\n".repeat(500);
    stays_flat("markdown", "build_markdown", &json!({ "topic": "t", "content": content }));
}

#[test]
fn spreadsheets_leave_no_memory_behind() {
    let rows: Vec<_> = (0..2000).map(|row| json!({ "name": format!("row {row}"), "value": row })).collect();
    let columns = json!([{ "key": "name", "header": "Name" }, { "key": "value", "header": "Value", "type": "number" }]);
    let sheets = json!([{ "name": "Data", "columns": columns, "rows": rows }]);
    stays_flat("spreadsheet", "build_spreadsheet", &json!({ "topic": "t", "sheets": sheets }));
}

#[test]
fn presentations_leave_no_memory_behind() {
    let bullets = ["87% of teams", "Two", "Three", "Four"];
    let layouts = ["cover", "twoCol", "stat", "cards", "timeline", "quote", "compare", "takeaways", "closing"];
    let slides = layouts.map(|layout| json!({ "layout": layout, "title": "Title", "bullets": bullets }));
    let html = format!("<!doctype html><html>{}</html>", "<p>Text</p>".repeat(20_000));
    stays_flat("presentation", "build_deck", &json!({ "topic": "t", "html": html, "spec": { "slides": slides } }));
}

/// Needs Chrome, like the ones below.
fn chrome_goes(end: &str) {
    let html = "<!doctype html><html><body><p>Hello</p></body></html>";
    let mut server = Server::start("pdf");
    for _ in 0..5 {
        server.call("build_pdf", json!({ "topic": "t", "html": html }));
    }
    let folder = server.folder.path().to_owned();
    assert!(Server::chromes(&folder) > 0);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1, "one Chrome for all documents");
    match end {
        "end of input" => drop(server.input.take()),
        signal => {
            let id = server.process.id().to_string();
            assert!(Command::new("kill").args(["-s", signal, &id]).status().unwrap().success());
        }
    }
    server.process.wait().unwrap();
    wait_until(&format!("Chrome survived {end}"), || Server::chromes(&folder) == 0);
    // Nothing can clean up after SIGKILL.
    if end != "KILL" {
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0, "files left after {end}");
    }
}

#[test]
fn chrome_goes_when_stopped() {
    chrome_goes("TERM");
}

#[test]
fn chrome_goes_when_the_input_ends() {
    chrome_goes("end of input");
}

#[test]
fn chrome_goes_when_killed() {
    chrome_goes("KILL");
}
