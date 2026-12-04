//! [`Launchd`]: a Mac's platform, on which the daemon runs as root under launchd; and its switch.
//!
//! The daemon is a NixOS host's ([`crate::serve`]) but for what the platform does: its state
//! directory is `/Library/Application Support/locket`, which holds the host's credential, it
//! notifies launchd of nothing, opens the secrets of its configuration itself at its start, and
//! forwards no journal. Its switch runs what `darwin-rebuild switch` runs ([`switch`]), with no
//! trial, and it appends the `Status` of the system the Mac runs once no switch runs. The
//! daemon's own job is among what an activation reloads: launchd then stops the daemon, the
//! activation runs on in its own process group, and the daemon launchd starts next reports what
//! it left.
//!
//! A switch holds the lock of its output file, `flock`'s, for as long as its commands run: the
//! lock is of the open file the commands write to, so it is held until the last of them exits,
//! whatever becomes of the daemon that started them. [`switch`] takes the lock, so one switch runs
//! at a time; [`running`] waits for it, so the system a Mac is read to run is one no switch is
//! changing.
//!
//! # State
//!
//! | Path in `/Library/Application Support/locket` | Written by | A function of |
//! |---|---|---|
//! | `locket` | `deploy`, and the relay's follower | the host's seed and the locket's relay |
//! | `log/`, `blobs/`, `ssh/` | as on NixOS | as on NixOS |
//! | the opened secrets, below the link `--secrets` names | the daemon, at its start | the closure's rekeyed secrets and the host's seed |
//! | `switch.log` | a switch | the last switch's output |

use std::fs::{DirBuilder, File, TryLockError};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use control::Status;
use identity::{Credential, Host};
use nix::System;
use tokio::process::{Child, Command};

use crate::platform::{Platform, Reporter};

/// The daemon's state directory, as macOS places a system service's data.
const STATE: &str = "/Library/Application Support/locket";

/// The output of the Mac's last switch, in the state directory.
const OUTPUT: &str = "switch.log";

/// How many of its output's last lines a failed switch's error holds, as many as nix prints of a
/// failed build's.
const LINES: usize = 25;

/// How often a switch under way is asked whether it has ended.
const POLL: Duration = Duration::from_secs(1);

/// Sends the daemon's events to standard error, which launchd writes to the job's log.
pub(crate) fn subscriber() {
    tracing_subscriber::fmt()
        .with_env_filter(crate::filter())
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
}

/// Returns the host's credential, `locket` in the state directory.
///
/// # Errors
///
/// The credential failing to read.
pub(crate) fn credential() -> Result<Credential<Host>> {
    let path = Path::new(STATE).join(Credential::<Host>::NAME);
    Credential::read(&path).with_context(|| format!("failed to read `{}`", path.display()))
}

/// A Mac under launchd: its state directory, the file of its credential, and the link below
/// which the daemon opens its secrets.
#[derive(Debug)]
pub(crate) struct Launchd {
    state: PathBuf,
    credential: PathBuf,
    secrets: PathBuf,
}

impl Launchd {
    /// Returns the Mac whose daemon opens its secrets below the link `secrets`.
    pub(crate) fn new(secrets: PathBuf) -> Self {
        Launchd {
            state: PathBuf::from(STATE),
            credential: Path::new(STATE).join(Credential::<Host>::NAME),
            secrets,
        }
    }
}

impl Platform for Launchd {
    fn state(&self) -> &Path {
        &self.state
    }

    fn secrets(&self) -> Option<&Path> {
        Some(&self.secrets)
    }

    fn credential(&self) -> Option<&Path> {
        Some(&self.credential)
    }

    /// Appends the `Status` of the system the Mac runs, read once no switch runs ([`running`]),
    /// so a switch a daemon before this one started, which outlives it, is waited for; and
    /// returns that system.
    async fn report(&self, reporter: &mut Reporter<'_>) -> Result<System> {
        let running = running(&self.state.join(OUTPUT)).await?;
        let status = Status::new(running.clone(), Ok(()));
        reporter.append(&status).await?;
        Ok(running)
    }

    /// Switches the Mac to `system` ([`switch`]), and returns inside `Ok` the failure the host's
    /// `Status` records: the switch's error, or the Mac running another system once it ended.
    async fn switch(&self, system: &System, _: &mut Reporter<'_>) -> Result<Result<(), String>> {
        if let Err(error) = switch(&self.state.join(OUTPUT), system).await {
            return Ok(Err(format!("{error:#}")));
        }
        let running = System::from_link(System::CURRENT).map_err(|error| error.to_string());
        Ok(running.and_then(|running| {
            if running == *system {
                Ok(())
            } else {
                Err(format!(
                    "failed to switch to `{system}`: the Mac runs `{running}`"
                ))
            }
        }))
    }
}

/// Switches this Mac to `system`, which its store holds: once no other switch runs, sets the
/// system profile to it, then runs its `activate`, their output written to `output` in place of
/// the switch's before.
///
/// # Errors
///
/// The output failing to open, and a command failing to run, to set the profile or to activate:
/// the error then holds the output's last lines and names the file.
async fn switch(output: &Path, system: &System) -> Result<()> {
    let file = locked(output).await?;
    file.set_len(0)
        .with_context(|| format!("failed to empty `{}`", output.display()))?;
    let [set, activate] = system.switch_commands();
    let switched = async {
        run(Command::from(set), &file)
            .await
            .with_context(|| format!("failed to set the system profile to `{system}`"))?;
        run(Command::from(activate), &file)
            .await
            .with_context(|| format!("failed to activate `{system}`"))
    };
    switched.await.map_err(|error| {
        let lines = std::iter::once(format!("{error:#}"))
            .chain(tail(output, LINES))
            .chain([format!("output in {}", output.display())]);
        anyhow!(lines.collect::<Vec<_>>().join("\n"))
    })
}

/// Returns the system this Mac runs, once no switch writing to `output` runs.
///
/// # Errors
///
/// The output failing to open, and the link to the running system failing to read.
async fn running(output: &Path) -> Result<System> {
    drop(locked(output).await?);
    Ok(System::from_link(System::CURRENT)?)
}

/// Opens the output at `path`, created with its directories when absent, and takes its lock,
/// waiting while a switch holds it.
async fn locked(path: &Path) -> Result<File> {
    if let Some(directory) = path.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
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
        let mut sh = Command::new("sh");
        sh.args(["-c", script]);
        sh
    }

    // A switch's command holds the output's lock until it exits, though the daemon that started
    // it has let go of the output and of the command: the next to take the lock waits for the
    // command's end, and finds what it wrote.
    #[tokio::test]
    async fn output_is_locked_until_the_switchs_command_exits() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("locket/switch.log");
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
        let ran = run(sh("echo first; echo second"), &again).await;
        ran.expect("a command that succeeds");
        let failed = run(sh("echo third >&2; exit 3"), &again).await;
        failed.expect_err("a command that fails");
        assert_eq!(tail(&path, 2), ["second", "third"]);
    }

    // A command runs in a process group of its own, which launchd leaves alone when it stops the
    // job of the process that started it.
    #[tokio::test]
    async fn command_runs_in_a_process_group_of_its_own() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("switch.log");
        let output = locked(&path).await.expect("the lock");
        let ran = run(sh("ps -o pgid= -p $$; echo $$"), &output).await;
        ran.expect("the command");
        let lines = tail(&path, 2);
        let [group, process] = lines.as_slice() else {
            panic!("expected the group and the process: {lines:?}");
        };
        assert_eq!(group.trim(), process);
        assert_ne!(*process, std::process::id().to_string());
    }
}
