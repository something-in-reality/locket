//! Subprocess plumbing shared by every module that shells out: run to
//! completion, bail on nonzero.

use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// Run to completion with stderr inherited and stdout discarded, bailing on a
/// nonzero exit.
pub(crate) fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} exited with {status}");
    }
    Ok(())
}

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
pub(crate) fn run_visible(cmd: &mut Command, what: &str) -> Result<()> {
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

/// Feed `input` to the child's stdin and wait; the write never touches disk.
pub(crate) fn pipe_into(cmd: &mut Command, input: &[u8], what: &str) -> Result<()> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {what}"))?;
    child
        .stdin
        .take()
        .with_context(|| format!("{what}: no stdin"))?
        .write_all(input)
        .with_context(|| format!("{what}: writing stdin"))?;
    let status = child
        .wait()
        .with_context(|| format!("waiting for {what}"))?;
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
