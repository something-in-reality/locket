//! The host process on macOS, under launchd: its command line, and the facilities the process
//! reads the host with, each the counterpart of one the process has on Linux.
//!
//! launchd starts the process at load and again whenever it exits, and stops it with SIGTERM.
//! What a restart keeps is on disk and in the RAM disk: the state directory, the credential, and
//! the opened secrets, which the RAM disk holds until the host shuts down. launchd has no
//! readiness protocol, no state directory and no credentials of its own, so the process creates
//! its state directory ([`state`]) and reads its credential from a file only root reads
//! ([`credential`]). A switch runs as a process of its own ([`switch`]), which outlives the
//! restart its activation causes when it changes the process's daemon.

mod ramdisk;
mod switch;

use std::fs::DirBuilder;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand};
use identity::Credential;

/// The link to the system the host runs, which nix-darwin's activation writes.
const CURRENT_SYSTEM: &str = "/run/current-system";

/// The system profile, which `darwin-rebuild` sets.
const SYSTEM_PROFILE: &str = "/nix/var/nix/profiles/system";

/// The process's state directory, as `nix.linux-builder` keeps `/var/lib/linux-builder`.
const STATE: &str = "/var/lib/belmont";

/// The host's credential: a file root owns and reads alone, where enrolment installs it.
const CREDENTIAL: &str = "/etc/belmont/credential";

/// The launchd service of the host process: nix-darwin's label for the daemon `belmont`, in the
/// system domain.
const SERVICE: &str = "system/org.nixos.belmont";

/// The command line.
#[derive(Debug, Parser)]
#[command(version, about = "Runs a darwin host's belmont process")]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

/// What the process runs.
#[derive(Debug, Subcommand)]
enum Command {
    /// Switches the host to `system`, and switches back on failure.
    #[command(hide = true)]
    Switch(switch::Switch),
}

#[tokio::main]
pub(crate) async fn main() -> Result<()> {
    let arguments = Arguments::parse();
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_owned());
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .with_writer(std::io::stderr)
        .init();
    match arguments.command {
        Command::Switch(switch) => switch.run().await,
    }
}

/// Returns the host's credential, read from [`CREDENTIAL`].
///
/// # Errors
///
/// What [`read_credential`] returns.
pub(crate) fn credential() -> Result<Credential> {
    read_credential(Path::new(CREDENTIAL))
}

/// Returns the credential at `path`, once the file is owned by this process's user and read by
/// that user alone, as OpenSSH refuses a private key others can read.
///
/// # Errors
///
/// The file failing to read, owned by another user or open to others, and the credential failing
/// to decode.
fn read_credential(path: &Path) -> Result<Credential> {
    let metadata = fs_err::metadata(path)?;
    let user = uzers::get_effective_uid();
    let mode = metadata.mode() & 0o7777;
    if metadata.uid() != user || mode & 0o077 != 0 {
        bail!(
            "expected {} owned by uid {user} and open to its owner alone, found uid {} and mode {mode:o}",
            path.display(),
            metadata.uid(),
        );
    }
    Credential::read(path).context("reading the host's credential")
}

/// Returns the process's state directory, [`STATE`], created readable by root alone when it is
/// missing.
///
/// # Errors
///
/// The directory failing to be created.
pub(crate) fn state() -> Result<PathBuf> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(STATE)
        .with_context(|| format!("creating {STATE}"))?;
    Ok(PathBuf::from(STATE))
}

/// Mounts a RAM disk at `path` unless one is mounted there ([`ramdisk::attach`]): macOS's `/run`
/// is a link to `/private/var/run`, on disk.
///
/// # Errors
///
/// What [`ramdisk::attach`] returns.
pub(crate) fn memory_directory(path: &Path) -> Result<()> {
    ramdisk::attach(path)
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt as _;

    use identity::{Names, Root, Seed};

    use super::*;

    // The credential reads from a file its user owns and reads alone, and is refused once the
    // file is open to its group.
    #[test]
    fn credential_reads_from_a_file_its_owner_alone_reads() {
        let root = Seed::<Root>::generate();
        let cluster = root.child(&"development".parse().expect("a name"));
        let log = cluster.child(&"laptop".parse().expect("a name")).id();
        let names = Names {
            cluster: "development".parse().expect("a name"),
            host: "laptop".parse().expect("a name"),
        };
        let minted = Credential::new(&root, names, log, None);
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("credential");
        fs_err::write(&path, minted.to_bytes().as_slice()).expect("a file");

        fs_err::set_permissions(&path, Permissions::from_mode(0o400)).expect("a mode");
        let read = read_credential(&path).expect("the credential");
        assert_eq!(read.seed().id(), minted.seed().id());

        fs_err::set_permissions(&path, Permissions::from_mode(0o440)).expect("a mode");
        let refused = read_credential(&path).expect_err("a credential its group reads");
        assert!(format!("{refused:#}").contains("mode 440"), "{refused:#}");
    }
}
