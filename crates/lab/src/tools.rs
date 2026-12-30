//! Programs of the host that build the stand.

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::Outcome;

/// Directories hidden inside of the stand: sockets of host services live there.
pub const HIDDEN_DIRS: [&str; 2] = ["/run", "/var/run"];

/// Everything that is called by name.
pub const ALL: [&str; 9] = [
    "unshare", "nsenter", "ip", "mount", "taskset", "prlimit", "openssl", "sh", "true",
];

/// Finds a program that stays available after the hidden directories are gone.
pub fn find(name: &str) -> Outcome<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path)
        .filter_map(|dir| dir.join(name).canonicalize().ok())
        .find(|file| file.is_file() && !HIDDEN_DIRS.iter().any(|dir| file.starts_with(dir)))
        .ok_or_else(|| format!("program {name} is not installed").into())
}

pub fn command(name: &str) -> Outcome<Command> {
    let mut command = Command::new(find(name)?);
    command.stdin(Stdio::null());
    Ok(command)
}

/// Runs a program to its end, its error output explains a failure.
pub fn run(name: &str, args: &[&str]) -> Outcome<()> {
    finish(command(name)?.args(args), name)
}

pub fn finish(command: &mut Command, name: &str) -> Outcome<()> {
    let output = command
        .output()
        .map_err(|error| format!("{name}: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let args: Vec<_> = command.get_args().map(OsStr::to_string_lossy).collect();
    let reason = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "{name} {} failed, {}: {}",
        args.join(" "),
        output.status,
        reason.trim()
    )
    .into())
}

/// Starts a program as root of its own user, network, mount and process namespaces.
///
/// The kernel ends everything inside together with this program.
pub fn isolated(program: &Path) -> Outcome<Command> {
    let mut dirs = BTreeSet::new();
    for tool in ALL {
        dirs.extend(find(tool)?.parent().map(Path::to_owned));
    }
    let mut command = command("unshare")?;
    // The usual directories may be links into a hidden one.
    command.env("PATH", env::join_paths(dirs)?);
    command
        .args(["--user", "--map-root-user", "--net", "--mount", "--pid"])
        .args(["--fork", "--kill-child", "--mount-proc", "--"])
        .arg(program);
    Ok(command)
}
