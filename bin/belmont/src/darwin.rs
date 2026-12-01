//! A darwin host on its Mac: [`Mac`], the value `belmont apply` takes to make the Mac the host.
//!
//! The Mac is the darwin host the first label of its host name names, which the host's system
//! sets, or, while its name names none, the one darwin host declared, which `belmont apply` asks
//! for ([`Mac::find`]); on any other machine there is none. [`Mac::switch`] writes the host's
//! secrets, each opened with the host's seed into its destination in its owner's home, mode 0600,
//! as the user belmont runs as, who owns each of them, and removes each destination it wrote
//! before that the declaration no longer names, as the user's manifest of written secrets lists
//! them; then, when the system differs from the one the Mac runs, it builds the system with the
//! local nix daemon and runs, through `sudo`, what `darwin-rebuild switch` runs
//! ([`System::switch_commands`]): the system's `nix-env --set` on the system profile, then the
//! system's `activate`, their output written to a file in the user's cache directory
//! ([`Mac::output`]). [`Mac::authorize`] has sudo ask for the password first, when it needs one.
//!
//! `serve` is the Mac's process, `belmont daemon <host>`, which the host's system runs under
//! launchd as its primary user: exec alone, as a NixOS host's process serves it, logging in that
//! user. The host's seed derives from the root seed, as [`Mac::find`] derives it.

use std::collections::BTreeSet;
use std::fs::DirBuilder;
use std::io::{self, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context as _, Result, bail};
use declaration::{Class, Declaration};
use identity::{Host, Name, Root, Seed};
use nix::{Daemon, Derivation, System};
use protocol::Change;
use protocol::process::{Content, File};
use tokio::process::Command;
use uzers::os::unix::UserExt as _;

use crate::live::Bar;

/// The mode of a written secret: read and written by its owner.
const SECRET: u32 = 0o600;

/// The mode of a directory created on the way to a secret: its owner's alone.
const DIRECTORY: u32 = 0o700;

/// The user's state directory of belmont, below the home, as macOS places an application's data.
const STATE: &str = "Library/Application Support/belmont";

/// The manifest of the secrets written for a cluster, below its directory in [`STATE`].
const MANIFEST: &str = "secrets";

/// The user's cache directory of belmont, below the home, as macOS places an application's
/// caches.
const CACHE: &str = "Library/Caches/belmont";

/// The output of the Mac's last activation, below its cluster's directory in [`CACHE`].
const OUTPUT: &str = "switch.log";

/// The garbage collector roots of the images the Mac's guests boot, below its cluster's directory
/// in [`CACHE`].
const IMAGES: &str = "images";

/// This Mac as a darwin host the cluster declares: the host and its seed.
pub(crate) struct Mac<'a> {
    declaration: &'a Declaration,
    host: &'a declaration::Host,
    seed: Seed<Host>,
}

impl<'a> Mac<'a> {
    /// Returns this Mac, whose host name is `nodename`, as the darwin host of `declaration` the
    /// first label of `nodename` names, in any case, or, when it names none, as the one darwin
    /// host declared, with the host's seed, which `root` derives. `None` when the declaration
    /// holds neither, and on any machine but a Mac.
    pub(crate) fn find(
        declaration: &'a Declaration,
        root: &Seed<Root>,
        nodename: &str,
    ) -> Option<Mac<'a>> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let host = host_of(declaration, nodename)?;
        Some(Mac {
            declaration,
            host,
            seed: root.child(declaration.name()).child(host.name()),
        })
    }

    /// Returns the host.
    pub(crate) fn host(&self) -> &'a declaration::Host {
        self.host
    }

    /// Returns whether `nodename`, this Mac's host name, names the host.
    pub(crate) fn named(&self, nodename: &str) -> bool {
        names(nodename, self.host.name())
    }

    /// Evaluates the host's system through `flake`.
    ///
    /// # Errors
    ///
    /// The system failing to evaluate.
    pub(crate) async fn system(&self, flake: &build::Flake<'_>) -> Result<Derivation<System>> {
        flake.system(self.host).await.with_context(|| {
            format!(
                "failed to evaluate the system of host `{}`",
                self.host.name()
            )
        })
    }

    /// Returns the guests of the host, which run on this Mac.
    pub(crate) fn guests(&self) -> impl Iterator<Item = &'a declaration::Host> + use<'a> {
        self.declaration.guests(self.host)
    }

    /// Returns the cluster's cache directory on this Mac, below the home as `~/<path>`:
    /// `~/Library/Caches/belmont/<cluster>`.
    fn cache(&self) -> PathBuf {
        Path::new("~")
            .join(CACHE)
            .join(self.declaration.name().as_str())
    }

    /// Returns the file the output of the Mac's activation is written to, below the home as
    /// `~/<path>`: `~/Library/Caches/belmont/<cluster>/switch.log`.
    pub(crate) fn output(&self) -> PathBuf {
        self.cache().join(OUTPUT)
    }

    /// Returns the directory that holds a garbage collector root of each image the Mac's guests
    /// boot, each link named for its image: `~/Library/Caches/belmont/<cluster>/images`, with the
    /// home resolved.
    ///
    /// # Errors
    ///
    /// The current user not found.
    pub(crate) fn images(&self) -> Result<PathBuf> {
        let images = self.cache().join(IMAGES);
        Ok(user()?.home_dir().join(images.strip_prefix("~")?))
    }

    /// Returns the last `count` lines of [`Mac::output`]; none when it holds none or fails to
    /// read.
    pub(crate) fn output_tail(&self, count: usize) -> Vec<String> {
        let Ok(user) = user() else {
            return Vec::new();
        };
        let path = self.output();
        let path = user
            .home_dir()
            .join(path.strip_prefix("~").unwrap_or(&path));
        let text = fs_err::read_to_string(path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let skipped = lines.len().saturating_sub(count);
        lines[skipped..]
            .iter()
            .map(|line| (*line).to_owned())
            .collect()
    }

    /// Asks for the user's password at the terminal when activating `derivation`, a system other
    /// than the one the Mac runs, needs one: before the system's first activation installs the
    /// sudoers rule that lets the user switch without it.
    ///
    /// # Errors
    ///
    /// `sudo` failing to run, or the password refused.
    pub(crate) fn authorize(&self, derivation: &Derivation<System>) -> Result<()> {
        if running().as_ref() == Some(&System::from(derivation)) {
            return Ok(());
        }
        let sudo = |args: &[&str], stdio: fn() -> Stdio| {
            #[expect(
                clippy::disallowed_methods,
                reason = "spawns `sudo`, which the darwin module owns"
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

    /// Makes this Mac the host: writes its secrets, opened with the host's seed, and when
    /// `derivation`, the host's system, is other than the one the Mac runs, builds it through
    /// `daemon` and activates it, `bar` in each phase, the activation's output written to
    /// [`Mac::output`]. Returns the system the Mac then runs.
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
        bar: &mut Bar,
    ) -> Result<System> {
        let user = user()?;
        let home = user.home_dir();
        let manifest = home
            .join(STATE)
            .join(self.declaration.name().as_str())
            .join(MANIFEST);
        secrets(self.host.files(), &self.seed, &user, &manifest)?;
        let system = System::from(derivation);
        if running().as_ref() == Some(&system) {
            return Ok(system);
        }
        let output = home.join(self.output().strip_prefix("~")?);
        if let Some(directory) = output.parent() {
            DirBuilder::new()
                .recursive(true)
                .mode(DIRECTORY)
                .create(directory)
                .with_context(|| format!("failed to create `{}`", directory.display()))?;
        }
        let output = fs_err::File::create(&output)?;
        bar.phase("building");
        let link = tempfile::tempdir()?;
        let system = derivation
            .build(daemon, &link.path().join("system"))
            .await
            .with_context(|| {
                format!("failed to build the system of host `{}`", self.host.name())
            })?;
        bar.phase("activating");
        bar.suspend(|| self.authorize(derivation))?;
        activate(&system, output.into_parts().0).await?;
        Ok(system)
    }
}

/// Serves exec as the darwin host `host` of the cluster this machine belongs to, until launchd
/// stops the process. Finds the cluster as each reaching verb does
/// ([`Settings::source`](crate::settings::Settings::source)), holds
/// its identity to the root seed, and binds the host's endpoint, under the key the host's seed
/// derives, on the relay the identity pins and on the hosts' port
/// ([`Relay::host`](protocol::Relay::host)). The endpoint admits the processes the cluster's key
/// signs, and serves admission and exec, whose sshd, run as this process's user, logs in that
/// user alone; its files are below `ssh` in the cluster's directory of belmont's state.
///
/// # Errors
///
/// The root seed or the cluster failing to read, the root seed being other than the cluster's,
/// the endpoint failing to bind, and exec's files failing to write.
#[cfg(target_os = "macos")]
pub(crate) async fn serve(settings: &crate::settings::Settings, host: &Name) -> Result<()> {
    use iroh::protocol::Router;
    use protocol::Relay;
    use protocol::admission::{self, Admission};
    use tokio::signal::unix::{SignalKind, signal};

    let root = settings.root()?;
    let membership = settings.source()?.membership()?;
    let cluster = root.child(membership.name());
    membership.cluster().verify(&cluster)?;
    let seed = cluster.child(host);
    let user = user()?;
    let name: identity::UserName = user
        .name()
        .to_str()
        .context("invalid user name: not UTF-8")?
        .parse()?;
    let state = user.home_dir().join(STATE).join(membership.name().as_str());
    let ssh = exec::Server::new(state.join("ssh"), &exec::Keys::from(&seed), &[name])
        .context("failed to write the sshd files")?;
    let admission = Admission::new(cluster.id());
    let endpoint = Relay::from(membership.cluster().relay().cloned())
        .host(|builder| {
            builder
                .secret_key(seed.endpoint_key())
                .hooks(admission.clone())
        })
        .await
        .context("failed to bind the host endpoint")?;
    let router = Router::builder(endpoint.clone())
        .accept(admission::ALPN, admission)
        .accept(exec::ALPN, ssh)
        .spawn();
    tracing::info!(id = %endpoint.id(), %host, "serving exec");
    let mut terminate = signal(SignalKind::terminate()).context("failed to handle SIGTERM")?;
    terminate.recv().await;
    router.shutdown().await.context("failed to stop the router")
}

/// Returns this process's user.
fn user() -> Result<uzers::User> {
    uzers::get_user_by_uid(uzers::get_current_uid()).context("current user not found")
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
fn host_of<'a>(declaration: &'a Declaration, nodename: &str) -> Option<&'a declaration::Host> {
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
    System::from_link(System::CURRENT).ok()
}

/// Writes each secret among `files`, opened with `seed`, at its path below `user`'s home with mode
/// 0600, creating the directories on the way with mode 0700, and records the destinations in
/// `manifest`. Each is checked to be `user`'s before anything changes; each destination
/// `manifest` lists and `files` no longer names is removed before the rest is written.
///
/// # Errors
///
/// A secret of another user, and a secret or the manifest failing to open, write or remove.
fn secrets(files: &[File], seed: &Seed<Host>, user: &uzers::User, manifest: &Path) -> Result<()> {
    let secrets: Vec<_> = files
        .iter()
        .filter_map(|file| match &file.content {
            Content::Secret(secret) => Some((file, secret)),
            Content::Source(_) => None,
        })
        .collect();
    let destination = |file: &File| file.path.below(user.home_dir());
    if let Some((file, _)) = secrets
        .iter()
        .find(|(file, _)| user.name() != file.owner.as_str())
    {
        bail!(
            "secret {} not permitted for user `{}`: owned by `{}`",
            file,
            user.name().to_string_lossy(),
            file.owner
        );
    }
    let destinations: BTreeSet<PathBuf> =
        secrets.iter().map(|(file, _)| destination(file)).collect();
    for written in written(manifest)?.difference(&destinations) {
        match fs_err::remove_file(written) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(error).context("failed to remove a stale secret");
            }
            _ => {}
        }
    }
    for (file, secret) in secrets {
        let plaintext = secret
            .open(seed)
            .with_context(|| format!("failed to open the secret of {file}"))?;
        let path = destination(file);
        write(&path, &plaintext)
            .with_context(|| format!("failed to write `{}`", path.display()))?;
    }
    let listed: String = destinations
        .iter()
        .map(|path| format!("{}\n", path.display()))
        .collect();
    write(manifest, listed.as_bytes())
        .with_context(|| format!("failed to write the manifest `{}`", manifest.display()))
}

/// Returns the destinations `manifest` lists, one per line; none when it is absent.
fn written(manifest: &Path) -> Result<BTreeSet<PathBuf>> {
    match fs_err::read_to_string(manifest) {
        Ok(text) => Ok(text.lines().map(PathBuf::from).collect()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(error) => Err(error).context("failed to read the manifest of written secrets"),
    }
}

/// Writes `contents` to `path` with mode 0600, whole, in its directory, which is created when
/// absent.
fn write(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path.parent().context("path has no parent directory")?;
    DirBuilder::new()
        .recursive(true)
        .mode(DIRECTORY)
        .create(parent)?;
    identity::file::write(path, SECRET, |file| file.write_all(contents))?;
    Ok(())
}

/// Runs, as root through `sudo`, what `darwin-rebuild switch` runs ([`System::switch_commands`]):
/// sets the system profile to `system`, then runs the system's `activate`, their output written to
/// `output`. The sudoers rule the system installs lets the primary user run both without a
/// password; before the system's first activation, [`Mac::authorize`] has sudo hold the user's.
async fn activate(system: &System, output: std::fs::File) -> Result<()> {
    let [set, activate] = system.switch_commands();
    sudo(&set, &output)
        .await
        .with_context(|| format!("failed to set the system profile to {system}"))?;
    sudo(&activate, &output)
        .await
        .with_context(|| format!("failed to activate {system}"))
}

/// Runs `command`'s program with its arguments as root through `sudo -H -n`, its standard input
/// this process's and its output written to `output`.
async fn sudo(command: &std::process::Command, output: &std::fs::File) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "spawns `sudo`, which the darwin module owns"
    )]
    let mut sudo = Command::new("sudo");
    sudo.args(["-H", "-n"])
        .arg(command.get_program())
        .args(command.get_args())
        .stdin(Stdio::inherit())
        .stdout(output.try_clone()?)
        .stderr(output.try_clone()?)
        .kill_on_drop(true);
    let status = sudo.status().await.context("failed to run sudo")?;
    if !status.success() {
        bail!("{sudo:?} exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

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
        secrets(&[], &laptop(), &dyl(dir.path()), &manifest).expect("the secrets");
        assert!(!dropped.exists());
        assert!(own.exists());
        assert_eq!(written(&manifest).expect("the manifest"), BTreeSet::new());
    }

    /// The user `dyl`, whose home is `home`.
    fn dyl(home: &Path) -> uzers::User {
        uzers::User::new(501, "dyl", 20).with_home_dir(home)
    }

    /// The seed of the darwin host `laptop`.
    fn laptop() -> Seed<Host> {
        Seed::<Root>::generate()
            .child(&"dev".parse().expect("a name"))
            .child(&"laptop".parse().expect("a name"))
    }

    /// A secret of `owner` at `path` below its home, holding `plaintext` sealed under `seed`.
    fn secret(seed: &Seed<Host>, owner: &str, path: &str, plaintext: &[u8]) -> File {
        let associated_data = [
            "users/dyl/home/token.secret".to_owned(),
            format!("~/{path}"),
        ];
        File {
            owner: owner.parse().expect("a user name"),
            path: path.to_owned().try_into().expect("a path"),
            content: Content::Secret(protocol::process::RekeyedSecret {
                sealed: seed.seal(&associated_data.each_ref().map(String::as_bytes), plaintext),
                associated_data,
            }),
        }
    }

    // A secret of another user than belmont's is refused before anything is written: neither the
    // secret nor the manifest.
    #[test]
    fn secret_of_another_user_is_refused_before_anything_is_written() {
        let dir = tempfile::tempdir().expect("a directory");
        let seed = laptop();
        let manifest = dir.path().join("state/dev/secrets");
        let files = [
            secret(&seed, "dyl", ".config/token", b"dyl's"),
            secret(&seed, "sam", ".config/token", b"sam's"),
        ];
        let refusal = secrets(&files, &seed, &dyl(dir.path()), &manifest).expect_err("sam's");
        assert!(
            refusal
                .to_string()
                .starts_with("secret ~sam/.config/token not permitted for user `dyl`"),
            "{refusal}"
        );
        assert!(!dir.path().join(".config").exists());
        assert!(!manifest.exists());
    }

    // A written secret is listed in the manifest, and once the declaration drops it, removed.
    #[test]
    fn written_secret_is_removed_once_dropped() {
        let dir = tempfile::tempdir().expect("a directory");
        let seed = laptop();
        let user = dyl(dir.path());
        let manifest = dir.path().join("state/dev/secrets");
        let path = dir.path().join(".config/token");
        secrets(
            &[secret(&seed, "dyl", ".config/token", b"opened")],
            &seed,
            &user,
            &manifest,
        )
        .expect("the secret");
        assert_eq!(fs_err::read(&path).expect("the secret"), b"opened");
        assert_eq!(
            written(&manifest).expect("the manifest"),
            BTreeSet::from([path.clone()])
        );
        secrets(&[], &seed, &user, &manifest).expect("no secret");
        assert!(!path.exists());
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
