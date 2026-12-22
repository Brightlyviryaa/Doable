//! Work on what users and the AI write that may take any amount of memory, time or
//! stack. Another process of this program does it, `rigo-api apart <task>`, so a bad
//! file ends only that one.

use std::{
    io::{Read, Write, stdin, stdout},
    process::Stdio,
    time::Duration,
};

use rustix::process::{Resource, Rlimit, setrlimit};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
    time::timeout,
};

use crate::{
    limits::{CODE_TIMEOUT, MAX_APART, MAX_APART_MEMORY, MAX_CODE_READERS, MAX_DOCUMENT_READERS, READER_TIMEOUT},
    turn::attached,
    visual,
};

pub type Outcome<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// `program` is this one.
async fn apart(program: &str, task: &str, input: &[u8], slots: &Semaphore, limit: Duration) -> Outcome<Vec<u8>> {
    let _slot = slots.acquire().await?;
    let mut child = Command::new(program)
        .args(["apart", task])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let (Some(mut to), Some(from)) = (child.stdin.take(), child.stdout.take()) else { return Err("no pipes".into()) };
    let work = async {
        // It reads everything before it answers.
        to.write_all(input).await?;
        drop(to);
        let mut output = Vec::new();
        from.take(MAX_APART as u64).read_to_end(&mut output).await?;
        if child.wait().await?.success() { Ok(output) } else { Err("it cannot be read".into()) }
    };
    timeout(limit, work).await?
}

/// The text of a document.
pub async fn document(program: &str, kind: &str, bytes: &[u8]) -> Outcome<String> {
    static SLOTS: Semaphore = Semaphore::const_new(MAX_DOCUMENT_READERS);
    let text = apart(program, kind, bytes, &SLOTS, READER_TIMEOUT).await?;
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// Something about code, asked and answered in JSON.
pub async fn code(program: &str, task: &str, asked: &serde_json::Value) -> Outcome<serde_json::Value> {
    static SLOTS: Semaphore = Semaphore::const_new(MAX_CODE_READERS);
    let answer = apart(program, task, &serde_json::to_vec(asked)?, &SLOTS, CODE_TIMEOUT).await?;
    Ok(serde_json::from_slice(&answer)?)
}

/// What the other process does.
pub fn here(task: &str) -> Outcome<()> {
    let limit = |resource, most| setrlimit(resource, Rlimit { current: Some(most), maximum: Some(most) });
    limit(Resource::As, MAX_APART_MEMORY)?;
    limit(Resource::Cpu, READER_TIMEOUT.as_secs())?;
    limit(Resource::Core, 0)?;
    let mut bytes = Vec::new();
    stdin().read_to_end(&mut bytes)?;
    let answer = match task {
        "check" => serde_json::to_vec(&visual::check(&serde_json::from_slice(&bytes)?))?,
        "adjust" => serde_json::to_vec(&visual::adjust(&serde_json::from_slice(&bytes)?))?,
        kind => attached::read(kind, bytes)?.into_bytes(),
    };
    stdout().write_all(&answer)?;
    Ok(())
}
