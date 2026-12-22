//! Child processes that cannot outlive their handle.
//!
//! Every child leads its own process group. Ending or dropping a handle signals
//! the whole group, so helpers started by a shell or a bundler go with it, and a
//! forgotten helper can never keep an output pipe (and the caller) waiting.

use std::{
    io,
    path::Path,
    process::{ExitStatus, Stdio},
    time::Duration,
};

use indexmap::IndexMap;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    sync::Notify,
    time::{sleep, timeout},
};

use crate::{sandbox::SynthDir, types::StdioMode};

/// How long output may keep coming after the command itself has exited.
const DRAIN_GRACE: Duration = Duration::from_millis(500);

/// A running jailed process.
pub struct JailedProcess {
    // Field order is drop order: stop the processes, then remove their files.
    group: Group,
    child: Child,
    _files: Option<SynthDir>,
}

impl JailedProcess {
    pub(crate) fn spawn(
        program: &str,
        args: &[String],
        cwd: &Path,
        env: &IndexMap<String, String>,
        stdio: StdioMode,
        files: Option<SynthDir>,
    ) -> io::Result<Self> {
        let output = || match stdio {
            StdioMode::Pipe | StdioMode::Both => Stdio::piped(),
            StdioMode::Inherit => Stdio::inherit(),
            StdioMode::Ignore => Stdio::null(),
        };
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(cwd)
            // Only what the caller chose: our own environment holds secrets.
            .env_clear()
            .envs(env)
            // Dev servers quit when a piped stdin turns out to be empty.
            .stdin(match stdio {
                StdioMode::Inherit => Stdio::inherit(),
                StdioMode::Both => Stdio::piped(),
                StdioMode::Pipe | StdioMode::Ignore => Stdio::null(),
            })
            .stdout(output())
            .stderr(output())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let child = command.spawn()?;
        Ok(Self {
            group: Group::led_by(&child),
            child,
            _files: files,
        })
    }

    /// `None` once the process has been waited for.
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// Waits for the process, then stops whatever it left behind.
    /// Safe to cancel and call again.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait().await?;
        self.group.kill();
        Ok(status)
    }

    /// Asks the group to stop. It may take its time or ignore this;
    /// [`shutdown`](Self::shutdown) does not take no for an answer.
    pub fn terminate(&mut self) {
        if !self.group.terminate() {
            let _ = self.child.start_kill();
        }
    }

    /// Kills the group now.
    pub fn kill(&mut self) {
        self.group.kill();
        let _ = self.child.start_kill();
    }

    /// Asks the process to stop and kills it after `grace`.
    pub async fn shutdown(mut self, grace: Duration) -> io::Result<ExitStatus> {
        self.terminate();
        if let Ok(status) = timeout(grace, self.wait()).await {
            return status;
        }
        self.kill();
        self.wait().await
    }
}

/// Kills its process group when dropped.
struct Group {
    #[cfg(unix)]
    leader: Option<rustix::process::Pid>,
}

impl Group {
    #[cfg(unix)]
    fn led_by(child: &Child) -> Self {
        let leader = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw);
        Self { leader }
    }

    #[cfg(not(unix))]
    fn led_by(_: &Child) -> Self {
        // Windows backends put the tree in a job object that dies with it.
        Self {}
    }

    /// False when there is no group to signal.
    fn terminate(&self) -> bool {
        #[cfg(unix)]
        if let Some(leader) = self.leader {
            return rustix::process::kill_process_group(leader, rustix::process::Signal::TERM)
                .is_ok();
        }
        false
    }

    /// At most once: after the group is gone its number can be reused.
    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(leader) = self.leader.take() {
            // Fails when nothing is left, which is what we want.
            let _ = rustix::process::kill_process_group(leader, rustix::process::Signal::KILL);
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// What to do with output past the limit.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    Kill,
    /// Read it and throw it away.
    Discard,
}

#[derive(Clone, Copy)]
pub struct CaptureOptions {
    pub timeout: Duration,
    /// Between asking and forcing the process to stop; `None` forces at once.
    pub grace: Option<Duration>,
    /// Bytes kept per stream.
    pub max_bytes: usize,
    pub overflow: Overflow,
}

pub struct Captured {
    pub status: ExitStatus,
    pub stdout: Stream,
    pub stderr: Stream,
    pub timed_out: bool,
}

#[derive(Default)]
pub struct Stream {
    pub bytes: Vec<u8>,
    pub overflowed: bool,
}

impl Stream {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    async fn fill(&mut self, source: Option<impl AsyncRead + Unpin>, max: usize, full: &Notify) {
        let Some(mut source) = source else { return };
        let mut chunk = [0; 8192];
        while let Ok(read @ 1..) = source.read(&mut chunk).await {
            let keep = read.min(max - self.bytes.len());
            self.bytes.extend_from_slice(&chunk[..keep]);
            if keep < read && !self.overflowed {
                self.overflowed = true;
                full.notify_one();
            }
        }
    }
}

/// Runs a process to its end and collects its output. Memory use is limited by
/// `max_bytes`, time by `timeout` plus `grace`.
pub async fn capture(mut process: JailedProcess, options: CaptureOptions) -> io::Result<Captured> {
    let (mut stdout, mut stderr) = (Stream::default(), Stream::default());
    let (out, err) = (process.take_stdout(), process.take_stderr());
    let full = Notify::new();
    let mut timed_out = false;
    let mut stopping = false;
    let status = {
        let mut reading = std::pin::pin!(async {
            tokio::join!(
                stdout.fill(out, options.max_bytes, &full),
                stderr.fill(err, options.max_bytes, &full),
            )
        });
        let mut deadline = std::pin::pin!(sleep(options.timeout));
        let mut drained = false;
        let status = loop {
            tokio::select! {
                // Not `process.wait()`: that also ends the group, and output
                // still in the pipes must be read first.
                status = process.child.wait() => break status?,
                _ = &mut reading, if !drained => drained = true,
                () = &mut deadline, if !stopping => {
                    match options.grace {
                        Some(grace) if !timed_out => {
                            process.terminate();
                            deadline.as_mut().reset(tokio::time::Instant::now() + grace);
                            timed_out = true;
                        }
                        _ => {
                            process.kill();
                            timed_out = true;
                            stopping = true;
                        }
                    }
                }
                () = full.notified(), if options.overflow == Overflow::Kill && !stopping => {
                    process.kill();
                    stopping = true;
                }
            }
        };
        if !drained && timeout(DRAIN_GRACE, &mut reading).await.is_err() {
            process.kill();
            let _ = timeout(DRAIN_GRACE, &mut reading).await;
        }
        status
    };
    process.group.kill();
    Ok(Captured {
        status,
        stdout,
        stderr,
        timed_out,
    })
}

/// Name of the signal that ended a process.
pub fn signal_name(status: &ExitStatus) -> Option<&'static str> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        let signal = status.signal()?;
        Some(match rustix::process::Signal::from_named_raw(signal) {
            Some(rustix::process::Signal::HUP) => "SIGHUP",
            Some(rustix::process::Signal::INT) => "SIGINT",
            Some(rustix::process::Signal::QUIT) => "SIGQUIT",
            Some(rustix::process::Signal::ILL) => "SIGILL",
            Some(rustix::process::Signal::TRAP) => "SIGTRAP",
            Some(rustix::process::Signal::ABORT) => "SIGABRT",
            Some(rustix::process::Signal::BUS) => "SIGBUS",
            Some(rustix::process::Signal::FPE) => "SIGFPE",
            Some(rustix::process::Signal::KILL) => "SIGKILL",
            Some(rustix::process::Signal::SEGV) => "SIGSEGV",
            Some(rustix::process::Signal::PIPE) => "SIGPIPE",
            Some(rustix::process::Signal::TERM) => "SIGTERM",
            Some(rustix::process::Signal::XCPU) => "SIGXCPU",
            Some(rustix::process::Signal::SYS) => "SIGSYS",
            _ => "SIGUNKNOWN",
        })
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}
