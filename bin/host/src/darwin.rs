//! The host process on macOS, under launchd: the credential and state directory at fixed paths,
//! a RAM disk for opened secrets, stderr as the subscriber, nix-darwin's links, and the switch as
//! a process group of its own.
//!
//! launchd starts the process at load and again whenever it exits, and stops it with SIGTERM.
//! What a restart keeps is on disk and in the RAM disk: the state directory, the credential, and
//! the opened secrets, which the RAM disk holds until the host shuts down. launchd has no
//! readiness protocol, no state directory and no credentials of its own, so the process creates
//! its state directory ([`state`]) and reads its credential from a file only root reads
//! ([`credential`]). A switch runs as a process of its own ([`switch`]), which outlives the
//! restart its activation causes when it changes the process's daemon.

mod ramdisk;
pub(crate) mod switch;

use std::convert::Infallible;
use std::fs::DirBuilder;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use identity::Credential;
use jiff::Timestamp;
use log::Log;
use protocol::Declarations;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing_subscriber::EnvFilter;

/// The link to the system the host runs, which nix-darwin's activation writes.
const CURRENT_SYSTEM: &str = "/run/current-system";

/// The system profile, which `darwin-rebuild` sets. nix-darwin's `activate-system` daemon links
/// [`CURRENT_SYSTEM`] to the system it names at each boot, so it is also the system the host
/// booted.
const SYSTEM_PROFILE: &str = "/nix/var/nix/profiles/system";

/// The process's state directory, as `nix.linux-builder` keeps `/var/lib/linux-builder`. Others
/// traverse it and list nothing: enrolment's `guests` directory below it is the admin group's.
const STATE: &str = "/var/lib/belmont";

/// The directory that holds each user's shpool socket, on disk, since macOS clears `/run` at
/// boot and nix-darwin's activation runs at no boot.
pub(crate) const SESSIONS: &str = "/var/lib/shpool";

/// The host's credential: a file root owns and reads alone, where enrolment installs it.
const CREDENTIAL: &str = "/etc/belmont/credential";

/// The launchd service of the host process: nix-darwin's label for the daemon `belmont`, in the
/// system domain.
const SERVICE: &str = "system/org.nixos.belmont";

/// What converge reads the host from: nix-darwin's links, by default.
#[derive(Debug, Clone)]
pub(crate) struct Paths {
    /// The link to the system the host runs.
    pub(crate) current: PathBuf,
    /// The link to the system the host booted: the system profile, which boot activates.
    pub(crate) booted: PathBuf,
    /// The system profile.
    pub(crate) profile: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            current: CURRENT_SYSTEM.into(),
            booted: SYSTEM_PROFILE.into(),
            profile: SYSTEM_PROFILE.into(),
        }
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

/// Returns the process's state directory, [`STATE`], created with mode 0711 when it is missing,
/// as enrolment creates it. An existing directory keeps its mode; what is private below it holds
/// its own.
///
/// # Errors
///
/// The directory failing to be created.
pub(crate) fn state() -> Result<PathBuf> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o711)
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

/// Sends the process's events through `filter` to stderr, launchd's `StandardErrorPath`. The
/// `Result` is the platform's signature, which Linux's journal connection fills.
pub(crate) fn subscriber(filter: EnvFilter) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    Ok(())
}

/// Returns once the process is ready: launchd has no readiness protocol, and counts a daemon
/// ready once it runs. The `Result` is the platform's signature, which Linux's `sd_notify` fills.
pub(crate) fn ready() -> Result<()> {
    Ok(())
}

/// Returns the journal time of the newest entry the host has forwarded: every entry, since
/// macOS forwards no diagnostics, so a failed build's `Deploy` waits for none. Spawns nothing
/// into `tasks`.
pub(crate) fn diagnostics(
    _tasks: &mut JoinSet<Result<Infallible>>,
    _log: &Log,
    _state: &Path,
    _declarations: &Declarations,
) -> watch::Receiver<Timestamp> {
    let (_, forwarded) = watch::channel(Timestamp::MAX);
    forwarded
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
