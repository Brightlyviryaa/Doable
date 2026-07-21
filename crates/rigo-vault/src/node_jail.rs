//! Runs project scripts under the Node.js permission model, which limits file
//! access and process creation from inside Node itself.
//!
//! The model is only available as flags on the `node` command line, so a command
//! such as `vite` has to be resolved to the script behind it first.

use std::{
    io::Read,
    path::{Path, PathBuf},
};

use crate::{Host, Os, host::resolve, types::WrappedCommand};

pub struct NodeJailOptions<'a> {
    pub jail: &'a Path,
    pub read_only_paths: &'a [PathBuf],
    pub allow_child_process: bool,
}

/// Rewrites `command` to run under the permission model. `None` when it is not a
/// Node.js script of this project, or there is no Node.js.
pub fn wrap(
    host: &Host,
    command: &str,
    args: &[String],
    cwd: &Path,
    options: &NodeJailOptions,
) -> Option<WrappedCommand> {
    let script = resolve_script(host, command, cwd)?;
    let node = host.node()?;
    let mut wrapped = flags(host, &node, options);
    wrapped.push(script.to_string_lossy().into_owned());
    wrapped.extend_from_slice(args);
    Some(WrappedCommand {
        command: node.to_string_lossy().into_owned(),
        args: wrapped,
        ..Default::default()
    })
}

/// Finds the script that a command name or path stands for.
pub fn resolve_script(host: &Host, command: &str, cwd: &Path) -> Option<PathBuf> {
    if has_script_extension(Path::new(command)) {
        return Some(resolve(cwd, command)).filter(|path| path.exists());
    }
    // From here on it must be the name of a package binary, not a path.
    if command.is_empty() || command.contains(['/', '\\']) || command == ".." {
        return None;
    }
    let bin = cwd.join("node_modules/.bin");
    let linked = if host.os == Os::Windows {
        script_in_cmd_shim(&bin, command)
    } else {
        // npm links to the script. pnpm writes a shell script instead, which
        // Node cannot run; package.json knows the real one.
        std::fs::canonicalize(bin.join(command))
            .ok()
            .filter(|path| is_node_script(path))
    };
    linked.or_else(|| script_in_package_json(command, cwd))
}

fn has_script_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext, "js" | "mjs" | "cjs" | "ts" | "mts"))
}

fn is_node_script(path: &Path) -> bool {
    if has_script_extension(path) {
        return true;
    }
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|file| file.take(128).read_to_end(&mut head));
    read.is_ok()
        && head.starts_with(b"#!")
        && head
            .split(|&byte| byte == b'\n')
            .next()
            .is_some_and(|line| line.windows(4).any(|word| word == b"node"))
}

/// A `.cmd` shim names its script in quotes: `"%dp0%\..\vite\bin\vite.js"`.
fn script_in_cmd_shim(bin: &Path, command: &str) -> Option<PathBuf> {
    let shim = std::fs::read_to_string(bin.join(format!("{command}.cmd"))).ok()?;
    let script = shim
        .split('"')
        .skip(1)
        .step_by(2)
        .find(|quoted| {
            [".js", ".mjs", ".cjs"]
                .iter()
                .any(|ext| quoted.ends_with(ext))
        })?
        .trim_start_matches("%~dp0")
        .trim_start_matches("%dp0%")
        .trim_start_matches(['\\', '/'])
        .replace('\\', "/");
    Some(resolve(bin, script)).filter(|path| path.exists())
}

fn script_in_package_json(command: &str, cwd: &Path) -> Option<PathBuf> {
    let package = cwd.join("node_modules").join(command);
    let text = std::fs::read_to_string(package.join("package.json")).ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&text).ok()?;
    let bin = match &manifest["bin"] {
        serde_json::Value::String(path) => path,
        bins => bins.get(command)?.as_str()?,
    };
    Some(resolve(&package, bin)).filter(|path| path.exists())
}

fn flags(host: &Host, node: &Path, options: &NodeJailOptions) -> Vec<String> {
    let jail = resolve(Path::new("/"), options.jail);
    let allow = |kind: &str, path: &Path| format!("--allow-fs-{kind}={}", path.display());
    let mut flags = vec![
        "--experimental-permission".to_owned(),
        allow("read", &jail),
        allow("read", &host.temp_dir),
        allow("read", node.parent().unwrap_or(node)),
    ];
    for path in options.read_only_paths {
        flags.push(allow("read", &resolve(Path::new("/"), path)));
    }
    flags.push(allow("write", &jail));
    flags.push(allow("write", &host.temp_dir));
    // esbuild and SWC are native addons that work in threads.
    flags.push("--allow-addons".into());
    flags.push("--allow-worker".into());
    if options.allow_child_process {
        flags.push("--allow-child-process".into());
    }
    flags
}
