//! Subprocess plumbing shared by everything that shells out — palm, its cli
//! and the member daemon: run to completion, bail on nonzero.

use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// Run to completion with stdout captured as the value, stderr inherited.
pub(crate) fn output(cmd: &mut Command, what: &str) -> Result<String> {
    let out = cmd
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("running {what}"))?;
    if !out.status.success() {
        bail!("{what} exited with {}", out.status);
    }
    String::from_utf8(out.stdout).with_context(|| format!("{what} output is not utf-8"))
}

/// Run a subprocess to completion with stdout/stderr inherited, bailing on a
/// nonzero exit.
pub fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} exited with {status}");
    }
    Ok(())
}

/// palm runs as the operator and escalates; the member daemon is already root.
pub(crate) fn escalate(program: impl AsRef<std::ffi::OsStr>) -> Command {
    if unsafe { libc::geteuid() } == 0 {
        Command::new(program)
    } else {
        let mut cmd = Command::new("sudo");
        cmd.arg(program);
        cmd
    }
}
