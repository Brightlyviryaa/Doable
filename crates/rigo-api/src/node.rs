//! Runs the Node API for as long as this program runs.

use std::{ffi::OsString, os::unix::process::ExitStatusExt, path::Path, process::{ExitStatus, Stdio}};

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

use crate::limits::STOP_TIMEOUT;

pub struct Node {
    child: Child,
    /// The leader of its process group: `pnpm` and `tsx` start others.
    group: Option<Pid>,
}

impl Node {
    pub fn start(command: &[OsString], port: u16, [projects, thumbnails, data]: [&Path; 3]) -> Result<Self, String> {
        let (program, args) = command.split_first().ok_or("no command for the Node API")?;
        let child = Command::new(program)
            .args(args)
            .env("API_NODE_PORT", port.to_string())
            .env("API_GATEWAY_PID", std::process::id().to_string())
            .env("DOABLE_PROJECTS_DIR", projects)
            .env("DOABLE_THUMBNAILS_DIR", thumbnails)
            .env("DATA_DIR", data)
            // It is not in the foreground, so reading the terminal would stop it.
            .stdin(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", program.display()))?;
        let group = child.id().and_then(|id| Pid::from_raw(id.cast_signed()));
        Ok(Self { child, group })
    }

    fn signal(&self, signal: Signal) {
        if let Some(group) = self.group {
            let _ = kill_process_group(group, signal);
        }
    }

    /// Returns when it has ended by itself.
    pub async fn ended(&mut self) -> String {
        match self.child.wait().await {
            Ok(status) => describe(status),
            Err(error) => error.to_string(),
        }
    }

    pub async fn stop(mut self) {
        self.signal(Signal::TERM);
        let _ = timeout(STOP_TIMEOUT, self.child.wait()).await;
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.signal(Signal::KILL);
    }
}

fn describe(status: ExitStatus) -> String {
    match status.signal() {
        Some(signal) => format!("ended by signal {signal}"),
        None => format!("exit code {}", status.code().unwrap_or(-1)),
    }
}
