//! A darwin host on its Mac: [`Mac`], the one value `belmont build <host>` and `belmont apply`
//! take to make the Mac the host.
//!
//! The Mac is the darwin host the first label of its host name names, which the host's system
//! sets, or, while its name names none, the one darwin host declared ([`Mac::find`]); on any
//! other machine there is none, and [`Mac::new`] refuses before anything is evaluated.
//! `belmont build <host>` makes the Mac that host whatever its name ([`Mac::new`]), so the first
//! activation needs no other step; from then on `belmont apply` on the Mac finds it by name.
//! [`Mac::switch`] writes the host's secrets, each opened with the host's seed into its
//! destination in its owner's home, mode 0600, as the user belmont runs as, who owns each of them,
//! and removes each destination it wrote before that the declaration no longer names, as the
//! user's manifest of written secrets lists them; then, when the system differs from the one the
//! Mac runs, it builds the system with the local nix daemon and runs, through `sudo`, what
//! `darwin-rebuild switch` runs: `nix-env --set` on the system profile, then the system's
//! `activate`.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{DirBuilder, Permissions};
use std::io::{self, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context as _, Result, bail};
use identity::{Host, Name, Root, Seed};
use lock::{Class, Declaration};
use nix::{Daemon, Derivation, System};
use protocol::Change;
use protocol::process::{Content, File};
use tokio::process::Command;

/// The profile nix-darwin's system is set in, which boot activates.
const SYSTEM_PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the Mac runs, which nix-darwin's activation writes.
const CURRENT_SYSTEM: &str = "/run/current-system";

/// The mode of a written secret: read and written by its owner.
const SECRET: u32 = 0o600;

/// The mode of a directory created on the way to a secret: its owner's alone.
const DIRECTORY: u32 = 0o700;

/// The user's state directory of belmont, below the home, as macOS places an application's data.
const STATE: &str = "Library/Application Support/belmont";

/// The manifest of the secrets written for a cluster, below its directory in [`STATE`].
const MANIFEST: &str = "secrets";

/// This Mac as a darwin host of the cluster: the host and its seed.
pub(crate) struct Mac<'a> {
    declaration: &'a Declaration,
    host: &'a lock::Host,
    seed: Seed<Host>,
}

impl<'a> Mac<'a> {
    /// Returns this Mac, whose host name is `nodename`, as the darwin host of `declaration` the
    /// first label of `nodename` names, in any case, or, when it names none, as the one darwin
    /// host declared. `None` when the declaration holds neither, and on any machine but a Mac.
    pub(crate) fn find(
        declaration: &'a Declaration,
        root: &Seed<Root>,
        nodename: &str,
    ) -> Option<Mac<'a>> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let host = host_of(declaration, nodename)?;
        Some(Mac::on(declaration, root, host))
    }

    /// Returns this Mac as the darwin host `host` of `declaration`, whatever its host name, with
    /// the host's seed, which `root` derives.
    ///
    /// # Errors
    ///
    /// Any machine but a Mac, where a darwin host's system neither builds nor activates.
    pub(crate) fn new(
        declaration: &'a Declaration,
        root: &Seed<Root>,
        host: &'a lock::Host,
    ) -> Result<Mac<'a>> {
        if !cfg!(target_os = "macos") {
            bail!(
                "host `{}` is a darwin host, whose system builds and activates on its Mac",
                host.name()
            );
        }
        Ok(Mac::on(declaration, root, host))
    }

    /// Returns the Mac as `host`, its seed derived from `root`.
    fn on(declaration: &'a Declaration, root: &Seed<Root>, host: &'a lock::Host) -> Mac<'a> {
        Mac {
            declaration,
            host,
            seed: root.child(declaration.name()).child(host.name()),
        }
    }

    /// Returns the host.
    pub(crate) fn host(&self) -> &'a lock::Host {
        self.host
    }

    /// Returns whether `nodename`, this Mac's host name, names the host.
    pub(crate) fn named(&self, nodename: &str) -> bool {
        names(nodename, self.host.name())
    }

    /// Evaluates the host's system through `composition`.
    ///
    /// # Errors
    ///
    /// The system failing to evaluate.
    pub(crate) async fn system(
        &self,
        composition: &build::Cluster<'_>,
    ) -> Result<Derivation<System>> {
        composition
            .system(self.host)
            .await
            .with_context(|| format!("evaluating the system of host `{}`", self.host.name()))
    }

    /// Returns the guests of the host, which run on this Mac.
    pub(crate) fn guests(&self) -> impl Iterator<Item = &'a lock::Host> + use<'a> {
        self.declaration.guests(self.host)
    }

    /// Makes this Mac the host: writes its secrets, opened with the host's seed, and when
    /// `derivation`, the host's system, is other than the one the Mac runs, builds it through
    /// `daemon` and activates it. Returns the system the Mac then runs.
    ///
    /// # Errors
    ///
    /// A secret owned by another user than this process's, or failing to open, write or remove,
    /// in which case nothing is activated; the build failing; and `sudo` setting the profile or
    /// activating failing.
    pub(crate) async fn switch(
        &self,
        derivation: &Derivation<System>,
        daemon: &mut Daemon,
    ) -> Result<System> {
        let home = std::env::home_dir().context("expected the user's home, found none")?;
        let manifest = home
            .join(STATE)
            .join(self.declaration.name().as_str())
            .join(MANIFEST);
        secrets(self.host.files(), &self.seed, &manifest)?;
        let system = System::from(derivation);
        if running().as_ref() == Some(&system) {
            return Ok(system);
        }
        let link = tempfile::tempdir()?;
        let system = derivation
            .build(daemon, &link.path().join("system"))
            .await
            .with_context(|| format!("building the system of host `{}`", self.host.name()))?;
        activate(&system).await?;
        Ok(system)
    }
}

/// Returns how `system` differs from the system this Mac runs: new before nix-darwin's first
/// activation.
pub(crate) fn change(system: &System) -> Change {
    match running() {
        None => Change::New,
        Some(running) if running == *system => Change::Unchanged,
        Some(_) => Change::Changes,
    }
}

/// Returns the darwin host of `declaration` that `nodename` names, or, when it names none, the
/// one darwin host declared.
fn host_of<'a>(declaration: &'a Declaration, nodename: &str) -> Option<&'a lock::Host> {
    let darwin = || {
        declaration
            .hosts()
            .filter(|host| host.class() == Class::Darwin)
    };
    darwin()
        .find(|host| names(nodename, host.name()))
        .or_else(|| {
            let mut darwin = darwin();
            match (darwin.next(), darwin.next()) {
                (Some(host), None) => Some(host),
                _ => None,
            }
        })
}

/// Returns this machine's host name.
pub(crate) fn nodename() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

/// Returns whether the machine whose host name is `nodename` is the host `name`: whether the first
/// label of `nodename` is `name`, as macOS appends `.local` to it.
fn names(nodename: &str, name: &Name) -> bool {
    nodename
        .split('.')
        .next()
        .is_some_and(|label| label.eq_ignore_ascii_case(name.as_str()))
}

/// Returns the system the Mac runs, or `None` before nix-darwin's first activation.
fn running() -> Option<System> {
    System::from_link(CURRENT_SYSTEM).ok()
}

/// Writes each secret among `files`, opened with `seed`, to its destination with mode 0600,
/// creating the directories on the way with mode 0700, and records the destinations in
/// `manifest`. Each is checked to be this process's user's before anything changes; each
/// destination `manifest` lists and `files` no longer names is removed before the rest is written.
///
/// # Errors
///
/// A secret of another user, this process's user unknown, and a secret or the manifest failing to
/// open, write or remove.
fn secrets(files: &[File], seed: &Seed<Host>, manifest: &Path) -> Result<()> {
    let secrets: Vec<_> = files
        .iter()
        .filter_map(|file| match &file.content {
            Content::Secret(secret) => Some((file, secret)),
            Content::Source(_) => None,
        })
        .collect();
    let user = uzers::get_current_username().context("expected this process's user, found none")?;
    if let Some((file, _)) = secrets.iter().find(|(file, _)| user != file.owner.as_str()) {
        bail!(
            "{} is a secret of `{}`, and belmont runs as `{}`: on a darwin host, belmont writes \
             the secrets of the user it runs as alone; nothing was written",
            file.destination,
            file.owner,
            user.to_string_lossy()
        );
    }
    let destinations: BTreeSet<PathBuf> = secrets
        .iter()
        .map(|(file, _)| PathBuf::from(file.destination.as_str()))
        .collect();
    for written in written(manifest)?.difference(&destinations) {
        match fs_err::remove_file(written) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(error).context("removing a secret the declaration no longer names");
            }
            _ => {}
        }
    }
    for (file, secret) in secrets {
        let plaintext = secret
            .open(seed)
            .with_context(|| format!("opening the secret of {}", file.destination))?;
        let path = PathBuf::from(file.destination.as_str());
        write(&path, &plaintext).with_context(|| format!("writing {}", path.display()))?;
    }
    let listed: String = destinations
        .iter()
        .map(|path| format!("{}\n", path.display()))
        .collect();
    write(manifest, listed.as_bytes())
        .with_context(|| format!("writing the manifest {}", manifest.display()))
}

/// Returns the destinations `manifest` lists, one per line; none when it is absent.
fn written(manifest: &Path) -> Result<BTreeSet<PathBuf>> {
    match fs_err::read_to_string(manifest) {
        Ok(text) => Ok(text.lines().map(PathBuf::from).collect()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(error) => Err(error).context("reading the manifest of written secrets"),
    }
}

/// Writes `contents` to `path` with mode 0600, through a temporary file beside it that replaces
/// whatever `path` held.
fn write(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("expected a directory above the file")?;
    DirBuilder::new()
        .recursive(true)
        .mode(DIRECTORY)
        .create(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(Permissions::from_mode(SECRET))?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// Runs, as root through `sudo`, what `darwin-rebuild switch` runs: sets the system profile to
/// `system`, then runs the system's `activate`. sudo asks for the user's password at the terminal.
async fn activate(system: &System) -> Result<()> {
    let toplevel = PathBuf::from(system.store_path());
    sudo(&[
        OsStr::new("nix-env"),
        OsStr::new("--profile"),
        OsStr::new(SYSTEM_PROFILE),
        OsStr::new("--set"),
        toplevel.as_os_str(),
    ])
    .await
    .with_context(|| format!("setting the system profile to {system}"))?;
    sudo(&[toplevel.join("activate").as_os_str()])
        .await
        .with_context(|| format!("activating {system}"))
}

/// Runs `command` as root through `sudo -H`, its standard streams this process's.
async fn sudo(command: &[&OsStr]) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "the darwin module alone runs sudo, which sets a Mac's profile and activates"
    )]
    let mut sudo = Command::new("sudo");
    sudo.arg("-H")
        .args(command)
        .stdin(Stdio::inherit())
        .kill_on_drop(true);
    let status = sudo.status().await.context("running sudo")?;
    if !status.success() {
        bail!("{sudo:?} exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // A machine is the host whose name is the first label of its host name, in any case.
    #[test]
    fn machine_is_the_host_its_host_name_names() {
        let laptop: Name = "laptop".parse().expect("a name");
        for nodename in ["laptop", "laptop.local", "Laptop.local"] {
            assert!(names(nodename, &laptop), "{nodename}");
        }
        for nodename in ["dev", "laptop-2", "mac.laptop", ""] {
            assert!(!names(nodename, &laptop), "{nodename}");
        }
    }

    // A destination the manifest lists and the declaration no longer names is removed, one the
    // manifest does not list is kept, and the manifest then lists what was written.
    #[test]
    fn secret_the_declaration_drops_is_removed() {
        let dir = tempfile::tempdir().expect("a directory");
        let dropped = dir.path().join("dropped");
        let own = dir.path().join("own");
        fs_err::write(&dropped, "sealed once").expect("a written secret");
        fs_err::write(&own, "the user's").expect("the user's file");
        let manifest = dir.path().join("state/dev/secrets");
        write(&manifest, format!("{}\n", dropped.display()).as_bytes()).expect("a manifest");
        let seed = Seed::<Root>::generate()
            .child(&"dev".parse().expect("a name"))
            .child(&"laptop".parse().expect("a name"));
        secrets(&[], &seed, &manifest).expect("the secrets");
        assert!(!dropped.exists());
        assert!(own.exists());
        assert_eq!(written(&manifest).expect("the manifest"), BTreeSet::new());
    }

    // A secret lands at its destination with mode 0600, the directories on the way 0700, and a
    // second write replaces the first.
    #[test]
    fn secret_is_written_for_its_owner_alone() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join(".config/git/credentials");
        write(&path, b"first").expect("the secret");
        write(&path, b"second").expect("the secret again");
        assert_eq!(fs_err::read(&path).expect("the file"), b"second");
        let mode = |path: &Path| {
            fs_err::metadata(path)
                .expect("the file")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&path), SECRET);
        assert_eq!(mode(&dir.path().join(".config/git")), DIRECTORY);
    }
}
