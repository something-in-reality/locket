//! `locket-trial`, as a host's system starts it: the platform's own commands do what [`trial::Host`] says.

use std::fs::{File, TryLockError};
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use clap::Parser;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use schema::nix::{StorePath, tail};

/// The link to the system that the host runs, which an activation writes.
const CURRENT: &str = "/run/current-system";

/// The profile, which names the system that the host boots.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The file of the folder that is locked while the host switches.
const LOCK: &str = "lock";

/// Runs the program in its arguments as a child that has no input: the shell alone has the lock, and not what the
/// program leaves running.
const RUN: &str = r#""$@" < /dev/null; exit"#;

/// The wait before the lock is tried again.
const POLL: Duration = Duration::from_millis(200);

/// Switches a host to the system that its controller asks for.
#[derive(Debug, Parser)]
#[command(name = "locket-trial")]
struct Arguments {
    /// The controller's folder.
    #[arg(long)]
    folder: PathBuf,
    /// The file for what the last command writes.
    #[arg(long)]
    log: PathBuf,
    /// The seconds in which another host must answer.
    #[arg(long)]
    limit: u64,
    /// The link to the system that the host runs.
    #[arg(long, default_value = CURRENT)]
    current: PathBuf,
    /// The profile that names the system that the host boots.
    #[arg(long, default_value = PROFILE)]
    profile: PathBuf,
    /// The program that ends once no activation runs.
    #[arg(long)]
    idle: PathBuf,
    /// The program that activates the system in its argument.
    #[arg(long)]
    activate: PathBuf,
    /// The program that has the host boot the system in its argument.
    #[arg(long)]
    keep: PathBuf,
    /// The program that restarts the host.
    #[arg(long)]
    restart: PathBuf,
}

/// A group of processes, which ends with this.
struct Group(Option<u32>);

impl Drop for Group {
    fn drop(&mut self) {
        let group = self.0.and_then(|id| i32::try_from(id).ok());
        if let Some(group) = group {
            // It has ended already where it is not there.
            let _ = killpg(Pid::from_raw(group), Signal::SIGKILL);
        }
    }
}

impl Arguments {
    /// Runs `program` for `system` once no other does that this program or one before it started, as one that was
    /// killed leaves an activation behind on a Mac.
    async fn alone(&self, program: &Path, system: &StorePath) -> Result<(), String> {
        let failed = |error: io::Error| format!("failed to lock `{LOCK}`: {error}");
        let mut options = File::options();
        let options = options.read(true).write(true).create(true).truncate(false);
        let lock = options.open(self.folder.join(LOCK)).map_err(failed)?;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => tokio::time::sleep(POLL).await,
                Err(TryLockError::Error(error)) => return Err(failed(error)),
            }
        }
        // The shell of `RUN` holds it as its input.
        self.ran(program, Some(system), lock.into()).await
    }

    /// Runs `program`, and returns the last lines that it writes where it fails.
    async fn ran(
        &self,
        program: &Path,
        system: Option<&StorePath>,
        input: Stdio,
    ) -> Result<(), String> {
        let failed = |error: io::Error| format!("failed to run `{}`: {error}", program.display());
        let log = fs_err::File::create(&self.log).map_err(failed)?;
        let mut command = std::process::Command::new("/bin/sh");
        command
            .args(["-c", RUN, "locket-trial"])
            .arg(program)
            .args(system.map(StorePath::as_str))
            .process_group(0)
            .stdin(input)
            .stdout(log.file().try_clone().map_err(failed)?)
            .stderr(log.into_file());
        let mut child = tokio::process::Command::from(command)
            .spawn()
            .map_err(failed)?;
        let mut group = Group(child.id());
        let status = child.wait().await.map_err(failed)?;
        // What it leaves running is the host's.
        group.0 = None;
        if status.success() {
            return Ok(());
        }
        let written = fs_err::read(&self.log).unwrap_or_default();
        let written = tail(String::from_utf8_lossy(&written).lines());
        Err(match written.is_empty() {
            true => status.to_string(),
            false => written,
        })
    }
}

/// Returns the system to which `link` leads.
fn system(link: &Path) -> io::Result<StorePath> {
    let system = fs_err::canonicalize(link)?;
    let system = system.to_string_lossy().parse();
    system.map_err(io::Error::other)
}

impl trial::Host for Arguments {
    async fn runs(&self) -> io::Result<StorePath> {
        system(&self.current)
    }

    async fn named(&self) -> io::Result<StorePath> {
        system(&self.profile)
    }

    async fn idle(&self) -> Result<(), String> {
        self.ran(&self.idle, None, Stdio::null()).await
    }

    async fn activate(&self, system: &StorePath) -> Result<(), String> {
        self.alone(&self.activate, system).await
    }

    async fn keep(&self, system: &StorePath) -> Result<(), String> {
        self.alone(&self.keep, system).await
    }

    async fn restart(&self) -> Result<(), String> {
        self.ran(&self.restart, None, Stdio::null()).await?;
        // It ends with the host.
        std::future::pending().await
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let arguments = Arguments::parse();
    let limit = Duration::from_secs(arguments.limit);
    match trial::run(&arguments, &arguments.folder, limit).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
