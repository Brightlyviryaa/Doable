use std::time::Duration;

use serde_json::json;

use crate::{
    ConfigGuard, Host, ResourceBackend, Tracer,
    node_jail::{self, NodeJailOptions},
    process::{CaptureOptions, JailedProcess, Overflow, capture, signal_name},
    types::{
        AuditKind, ExecOptions, ExecResult, ResourceLimits, SpawnOptions, StdioMode, VaultError,
        VaultOptions, audit,
    },
};

/// Commands that write more than this per stream are stopped.
const MAX_OUTPUT: usize = 1024 * 1024;
/// Characters of each stream handed to the caller.
const MAX_REPORTED: usize = 50_000;

/// Starts untrusted commands behind up to three layers, each optional: config
/// lockdown, the Node.js permission model, and OS resource limits.
pub struct Vault {
    host: Host,
    backend: ResourceBackend,
    guard: ConfigGuard,
    options: VaultOptions,
    tracer: Tracer,
}

impl Vault {
    /// Finds out which backend works on this machine, which can take a moment.
    /// Create one vault and share it.
    pub async fn new(host: Host, options: VaultOptions) -> Self {
        let backend = ResourceBackend::detect(&host, options.backend.as_deref()).await;
        Self {
            backend,
            guard: ConfigGuard::new(&options.templates, &options.locked_files)
                .with_audit(options.on_audit.clone()),
            tracer: options.tracer.clone(),
            host,
            options,
        }
    }

    pub fn backend(&self) -> ResourceBackend {
        self.backend
    }

    /// See [`ConfigGuard::is_locked`].
    pub fn is_locked_file(&self, path: &str) -> bool {
        self.guard.is_locked(path)
    }

    pub fn locked_file_names(&self) -> impl Iterator<Item = &str> {
        self.guard.locked_file_names()
    }

    /// See [`ConfigGuard::lock`].
    pub async fn lock_configs(
        &self,
        project: &std::path::Path,
        framework: Option<&str>,
    ) -> Result<Vec<String>, VaultError> {
        let span = self.tracer.start(
            "vault.lockConfigs",
            json!({ "projectPath": project, "frameworkId": framework }),
        );
        let result = self.guard.lock(project, framework).await;
        match &result {
            Ok(files) => span.end(json!({ "filesLocked": files.len(), "files": files })),
            Err(error) => span.fail(error),
        }
        result
    }

    /// Starts a long-running process. It stops when the handle is dropped.
    pub async fn spawn(
        &self,
        command: &str,
        args: &[String],
        options: &SpawnOptions,
    ) -> Result<JailedProcess, VaultError> {
        let span = self.tracer.start(
            "vault.spawn",
            json!({
                "command": command,
                "cwd": options.cwd,
                "jail": options.jail,
                "backend": self.backend.name(),
            }),
        );

        if options.lock_configs {
            let lock = span.child("vault.config_lock", json!({ "cwd": options.cwd }));
            match self.guard.lock(&options.cwd, None).await {
                Ok(files) => {
                    lock.end(json!({ "filesLocked": files.len(), "files": files }));
                    if !files.is_empty() {
                        self.audit(
                            AuditKind::ConfigLock,
                            json!({ "files": files, "projectPath": options.cwd }),
                        );
                    }
                }
                Err(error) => {
                    lock.fail(&error);
                    span.fail(&error);
                    return Err(error);
                }
            }
        }

        let mut command_line = (command.to_owned(), args.to_vec());
        let jail = options
            .jail
            .as_ref()
            .filter(|_| self.options.permission_model != Some(false));
        if let Some(jail) = jail {
            let jail_span = span.child(
                "vault.permission_jail",
                json!({ "jail": jail, "blockChildProcess": options.block_child_process }),
            );
            let read_only = [&self.options.read_only_paths[..], &options.read_only_paths].concat();
            let jailed = node_jail::wrap(
                &self.host,
                command,
                args,
                &options.cwd,
                &NodeJailOptions {
                    jail,
                    read_only_paths: &read_only,
                    allow_child_process: !options.block_child_process,
                },
            );
            if let Some(jailed) = jailed {
                let script = jailed.args[jailed.args.len() - args.len() - 1].clone();
                jail_span.end(json!({ "applied": true, "resolvedScript": script }));
                self.audit(
                    AuditKind::PermissionJail,
                    json!({
                        "jail": jail,
                        "blockChildProcess": options.block_child_process,
                        "extraReadPaths": read_only.len(),
                        "resolvedScript": script,
                    }),
                );
                command_line = (jailed.command, jailed.args);
            } else {
                jail_span.end(json!({ "applied": false, "warning": "script not resolved" }));
                self.audit(
                    AuditKind::PermissionJail,
                    json!({
                        "warning": format!("Could not resolve \"{command}\" as Node.js script — Permission Model skipped"),
                        "command": command,
                        "cwd": options.cwd,
                    }),
                );
            }
        }

        let limits = self.limits(options.resource_limits.as_ref());
        let limit_span = span.child(
            "vault.resource_limits",
            json!({
                "backend": self.backend.name(),
                "limits": limits,
                "blockNetwork": options.block_outbound_net,
            }),
        );
        let (program, args) = command_line;
        let started = self
            .backend
            .wrap_spawn(
                &self.host,
                &program,
                &args,
                &limits,
                options.block_outbound_net,
            )
            .and_then(|wrapped| {
                let mut env = options.env.clone();
                env.extend(wrapped.env);
                Ok(JailedProcess::spawn(
                    &wrapped.command,
                    &wrapped.args,
                    &options.cwd,
                    &env,
                    options.stdio,
                    None,
                )?)
            });
        match started {
            Ok(process) => {
                let pid = process.pid();
                limit_span.end(json!({ "pid": pid }));
                self.audit(
                    AuditKind::Spawn,
                    json!({
                        "command": command,
                        "pid": pid,
                        "backend": self.backend.name(),
                        "permissionModel": jail.is_some(),
                        "jail": options.jail,
                    }),
                );
                span.end(json!({ "pid": pid, "backend": self.backend.name() }));
                Ok(process)
            }
            Err(error) => {
                limit_span.fail(&error);
                span.fail(&error);
                Err(error)
            }
        }
    }

    /// Runs any command to its end inside the strongest file jail the backend
    /// has. A command that cannot start is reported as exit code 1.
    pub async fn exec(
        &self,
        command: &str,
        args: &[String],
        options: &ExecOptions,
    ) -> Result<ExecResult, VaultError> {
        let span = self.tracer.start(
            "vault.exec",
            json!({
                "command": command,
                "cwd": options.cwd,
                "jail": options.jail,
                "backend": self.backend.name(),
            }),
        );
        let result = self.run(command, args, options).await;
        match &result {
            Ok(result) => {
                self.audit(
                    AuditKind::Spawn,
                    json!({
                        "command": command,
                        "kind": "exec",
                        "exitCode": result.exit_code,
                        "killed": result.killed,
                        "backend": self.backend.name(),
                        "jail": options.jail,
                    }),
                );
                span.end(json!({
                    "exitCode": result.exit_code,
                    "killed": result.killed,
                    "stdoutLen": result.stdout.len(),
                    "stderrLen": result.stderr.len(),
                }));
            }
            Err(error) => span.fail(error),
        }
        result
    }

    async fn run(
        &self,
        command: &str,
        args: &[String],
        options: &ExecOptions,
    ) -> Result<ExecResult, VaultError> {
        let wrapped = self.backend.wrap_exec(
            &self.host,
            command,
            args,
            &self.limits(options.resource_limits.as_ref()),
            options.block_network,
            &options.jail,
        )?;
        let mut env = options.env.clone();
        env.extend(wrapped.env);
        let process = JailedProcess::spawn(
            &wrapped.command,
            &wrapped.args,
            &options.cwd,
            &env,
            StdioMode::Pipe,
            None,
        );
        let process = match process {
            Ok(process) => process,
            Err(error) => {
                return Ok(ExecResult {
                    exit_code: Some(1),
                    stdout: String::new(),
                    stderr: error.to_string(),
                    killed: false,
                    signal: None,
                });
            }
        };
        let captured = capture(
            process,
            CaptureOptions {
                timeout: options.timeout,
                grace: None::<Duration>,
                max_bytes: MAX_OUTPUT,
                overflow: Overflow::Kill,
            },
        )
        .await?;
        let shorten = |text: String| match text.char_indices().nth(MAX_REPORTED) {
            Some((end, _)) => text[..end].to_owned(),
            None => text,
        };
        Ok(ExecResult {
            exit_code: captured.status.code(),
            killed: captured.timed_out || captured.stdout.overflowed || captured.stderr.overflowed,
            stdout: shorten(captured.stdout.text()),
            stderr: shorten(captured.stderr.text()),
            signal: signal_name(&captured.status),
        })
    }

    fn limits(&self, specific: Option<&ResourceLimits>) -> ResourceLimits {
        specific
            .or(self.options.resource_limits.as_ref())
            .cloned()
            .unwrap_or_default()
    }

    fn audit(&self, kind: AuditKind, details: serde_json::Value) {
        audit(self.options.on_audit.as_ref(), kind, details);
    }
}
