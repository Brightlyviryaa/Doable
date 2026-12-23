//! Other programs that are run to the end, in the folder of a project.

use std::{env::var_os, path::Path, process::Stdio, time::Duration};

use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    time::timeout,
};

use crate::limits::MAX_OUTPUT;

pub struct Output {
    pub ok: bool,
    pub out: Vec<u8>,
    pub error: String,
}

/// People write the files in such a folder, and programs read some of them, so
/// the programs do not get what is secret in the environment of this one.
pub(crate) const ENVIRONMENT: [&str; 11] = [
    "PATH", "HOME", "TMPDIR", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "no_proxy",
    "NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE",
];

pub async fn run(folder: &Path, program: &str, args: &[&str], limit: Duration) -> Result<Output, String> {
    run_with(folder, program, args, &[], limit).await
}

/// `secrets` are in the environment, as everybody can see the arguments.
pub async fn run_with(
    folder: &Path,
    program: &str,
    args: &[&str],
    secrets: &[(&str, &str)],
    limit: Duration,
) -> Result<Output, String> {
    let work = async {
        let mut child = Command::new(program)
            .args(args)
            .current_dir(folder)
            .env_clear()
            .envs(ENVIRONMENT.iter().filter_map(|name| Some((name, var_os(name)?))))
            .env("GIT_TERMINAL_PROMPT", "0")
            .envs(secrets.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| format!("cannot start {program}: {error}"))?;
        let (out, error) = tokio::try_join!(read(child.stdout.take()), read(child.stderr.take()))?;
        let status = child.wait().await.map_err(|error| error.to_string())?;
        Ok(Output { ok: status.success(), out, error: String::from_utf8_lossy(&error).trim_end().to_owned() })
    };
    timeout(limit, work).await.unwrap_or_else(|_| Err(format!("{program} took too long")))
}

async fn read(stream: Option<impl AsyncRead + Unpin>) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    if let Some(stream) = stream {
        stream.take(MAX_OUTPUT as u64 + 1).read_to_end(&mut bytes).await.map_err(|error| error.to_string())?;
    }
    if bytes.len() > MAX_OUTPUT { Err("too much output".into()) } else { Ok(bytes) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn programs_end_and_do_not_say_too_much() {
        let run = async |script: &str| run(Path::new("/"), "sh", &["-c", script], Duration::from_millis(500)).await;
        let output = run("echo a; echo b >&2; exit 3").await.unwrap();
        assert_eq!((output.ok, output.out.as_slice(), output.error.as_str()), (false, &b"a\n"[..], "b"));
        assert_eq!(run("sleep 9").await.err().unwrap(), "sh took too long");
        assert!(run("while :; do printf '%01000000d' 0; done").await.is_err());
        assert_eq!(run("env | grep -c CARGO").await.unwrap().out, b"0\n");
    }
}
