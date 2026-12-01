//! A Mac's switch to a nix-darwin system: what `darwin-rebuild switch` runs, as root through
//! `sudo` ([`System::switch_commands`]), its output written to a file in the user's cache
//! directory, `~/Library/Caches/belmont/<cluster>/switch.log`.
//!
//! A switch holds the output file's lock, `flock`'s, for as long as its commands run: the lock is
//! of the open file the commands write to, so it is held until the last of them exits, whatever
//! becomes of the process that started them. The commands run in a process group of their own,
//! which launchd leaves alone when it stops the daemon's job, as an activation does that changes
//! the job. [`switch`] takes the lock, so one switch runs at a time; [`running`] waits for it, so
//! the system a Mac is read to run is one no switch is changing.

use std::fs::{DirBuilder, File, TryLockError};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use identity::Name;
use nix::System;
use tokio::process::{Child, Command};

use super::{CACHE, cache};

/// The output of the Mac's last switch, in its cluster's cache directory ([`cache`]).
const OUTPUT: &str = "switch.log";

/// The mode of the directories created on the way to the output: their owner's alone.
const DIRECTORY: u32 = 0o700;

/// How many of its output's last lines a failed switch's error holds, as many as nix prints of a
/// failed build's.
const LINES: usize = 25;

/// How often a switch under way is asked whether it has ended.
const POLL: Duration = Duration::from_secs(1);

/// Returns the file the output of a Mac's switch for the cluster `cluster` is written to, below
/// the home as `~/<path>`: `~/Library/Caches/belmont/<cluster>/switch.log`.
fn output(cluster: &Name) -> PathBuf {
    Path::new("~")
        .join(CACHE)
        .join(cluster.as_str())
        .join(OUTPUT)
}

/// Returns [`output`] of `cluster` with the home resolved.
fn path(cluster: &Name) -> Result<PathBuf> {
    Ok(cache(cluster)?.join(OUTPUT))
}

/// Has sudo ask for the user's password at the terminal when running a command as root needs
/// one: before a Mac's first activation installs the sudoers rule that lets its primary user
/// switch without it.
///
/// # Errors
///
/// `sudo` failing to run, and the password refused.
pub fn authorize() -> Result<()> {
    let sudo = |args: &[&str], stdio: fn() -> Stdio| {
        #[expect(
            clippy::disallowed_methods,
            reason = "spawns `sudo`, which the daemon's darwin module owns"
        )]
        std::process::Command::new("sudo")
            .args(args)
            .stdin(stdio())
            .stdout(Stdio::null())
            .stderr(stdio())
            .status()
            .context("failed to run sudo")
    };
    if sudo(&["-n", "-l"], Stdio::null)?.success() {
        return Ok(());
    }
    let status = sudo(&["-v"], Stdio::inherit)?;
    if !status.success() {
        bail!("sudo refused the password: {status}");
    }
    Ok(())
}

/// Switches this Mac to `system`, a system of the cluster `cluster` its store holds: once no
/// other switch runs, sets the system profile to it, then runs its `activate`, as root, their
/// output written to `~/Library/Caches/belmont/<cluster>/switch.log` in place of the switch's
/// before. The sudoers rule the system installs lets the Mac's primary user run both without a
/// password; before the first activation, [`authorize`] has sudo hold the user's.
///
/// # Errors
///
/// The output failing to open, and `sudo` failing to run, to set the profile or to activate: the
/// error then holds the output's last lines and names the file.
pub async fn switch(cluster: &Name, system: &System) -> Result<()> {
    let path = path(cluster)?;
    let output = locked(&path).await?;
    output
        .set_len(0)
        .with_context(|| format!("failed to empty `{}`", path.display()))?;
    let [set, activate] = system.switch_commands();
    let switched = async {
        run(sudo(&set), &output)
            .await
            .with_context(|| format!("failed to set the system profile to `{system}`"))?;
        run(sudo(&activate), &output)
            .await
            .with_context(|| format!("failed to activate `{system}`"))
    };
    switched.await.map_err(|error| {
        let lines = std::iter::once(format!("{error:#}"))
            .chain(tail(&path, LINES))
            .chain([format!("output in {}", self::output(cluster).display())]);
        anyhow!(lines.collect::<Vec<_>>().join("\n"))
    })
}

/// Returns the system this Mac runs, once no switch of the cluster `cluster` runs.
///
/// # Errors
///
/// The output failing to open, and the link to the running system failing to read.
pub(crate) async fn running(cluster: &Name) -> Result<System> {
    drop(locked(&path(cluster)?).await?);
    Ok(System::from_link(System::CURRENT)?)
}

/// Opens the output at `path`, created with its directories when absent, and takes its lock,
/// waiting while a switch holds it.
async fn locked(path: &Path) -> Result<File> {
    if let Some(directory) = path.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(DIRECTORY)
            .create(directory)
            .with_context(|| format!("failed to create `{}`", directory.display()))?;
    }
    let output = fs_err::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)?
        .into_parts()
        .0;
    loop {
        match output.try_lock() {
            Ok(()) => return Ok(output),
            Err(TryLockError::WouldBlock) => tokio::time::sleep(POLL).await,
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("failed to lock `{}`", path.display()));
            }
        }
    }
}

/// Returns `command`'s program with its arguments as root through `sudo -H -n`.
fn sudo(command: &std::process::Command) -> Command {
    #[expect(
        clippy::disallowed_methods,
        reason = "spawns `sudo`, which the daemon's darwin module owns"
    )]
    let mut sudo = Command::new("sudo");
    sudo.args(["-H", "-n"])
        .arg(command.get_program())
        .args(command.get_args());
    sudo
}

/// Starts `command` in a process group of its own, with no standard input and its output written
/// to `output`, whose lock it then holds with this process.
fn spawn(mut command: Command, output: &File) -> Result<Child> {
    command
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output.try_clone()?)
        .process_group(0);
    command
        .spawn()
        .with_context(|| format!("failed to run {command:?}"))
}

/// Runs `command` to its end ([`spawn`]).
async fn run(command: Command, output: &File) -> Result<()> {
    let ran = format!("{command:?}");
    let status = spawn(command, output)?.wait().await?;
    if !status.success() {
        bail!("{ran} exited with {status}");
    }
    Ok(())
}

/// Returns the last `count` lines of the output at `path`; none when it holds none or fails to
/// read.
fn tail(path: &Path, count: usize) -> Vec<String> {
    let bytes = fs_err::read(path).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let skipped = lines.len().saturating_sub(count);
    lines[skipped..]
        .iter()
        .map(|line| (*line).to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use tokio::time::Instant;

    use super::*;

    /// `script` as a command of the shell.
    fn sh(script: &str) -> Command {
        #[expect(
            clippy::disallowed_methods,
            reason = "spawns `sh`, which stands for a switch's command in this test"
        )]
        let mut sh = Command::new("sh");
        sh.args(["-c", script]);
        sh
    }

    // A switch's command holds the output's lock until it exits, though the process that started
    // it has let go of the output and of the command: the next to take the lock waits for the
    // command's end, and finds what it wrote.
    #[tokio::test]
    async fn output_is_locked_until_the_switchs_command_exits() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("cluster/switch.log");
        let output = locked(&path).await.expect("the lock");
        let command = spawn(sh("sleep 2; echo activated"), &output).expect("a command");
        drop((output, command));

        let started = Instant::now();
        let again = locked(&path)
            .await
            .expect("the lock, once the command exits");
        assert!(started.elapsed() >= Duration::from_secs(1));
        assert_eq!(tail(&path, LINES), ["activated"]);

        again.set_len(0).expect("an empty output");
        run(sh("echo first; echo second"), &again)
            .await
            .expect("a command that succeeds");
        let failed = run(sh("echo third >&2; exit 3"), &again).await;
        let failed = failed.expect_err("a command that fails").to_string();
        assert!(failed.ends_with("exited with exit status: 3"), "{failed}");
        assert_eq!(tail(&path, 2), ["second", "third"]);
    }

    // A command runs in a process group of its own, which launchd leaves alone when it stops the
    // job of the process that started it.
    #[tokio::test]
    async fn command_runs_in_a_process_group_of_its_own() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("switch.log");
        let output = locked(&path).await.expect("the lock");
        run(sh("ps -o pgid= -p $$; echo $$"), &output)
            .await
            .expect("the command");
        let lines = tail(&path, 2);
        let [group, process] = lines.as_slice() else {
            panic!("expected the group and the process: {lines:?}");
        };
        assert_eq!(group.trim(), process);
        assert_ne!(*process, std::process::id().to_string());
    }
}
