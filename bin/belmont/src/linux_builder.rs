//! [`LinuxBuilder`]: a Linux nix builder on a Mac, for the builds that bring up its guests.
//!
//! It is nixpkgs' `darwin.linux-builder` from the cluster's nixpkgs, sized by [`MEMORY`] and
//! [`CORES`], run under QEMU as the user belmont runs as, headless. Its disk, which holds its
//! store, its key and its runner live in [`DIRECTORY`] under the user's home, so a bring-up that
//! failed starts again with the store it had. The guest admits the key, which the local nix daemon
//! reads from that directory; nix trusts the guest's host key, the one nixpkgs ships with the
//! profile, which the machines entry states. A connection to the daemon from
//! [`LinuxBuilder::daemon`] names the guest in its `builders` setting, so its builds for Linux run
//! there and nothing in nix's configuration changes. [`LinuxBuilder::stop`] stops QEMU by its
//! process id, and dropping the builder kills it; [`LinuxBuilder::discard`] deletes the directory
//! once the bring-up is over.

use std::collections::BTreeMap;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::net::Ipv4Addr;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use build::Cluster;
use nix::{Daemon, Derivation, Expression, FileSystemObject, Output, Platform, Tree};
use rustix::process::{Pid, Signal, kill_process};
use ssh_key::private::Ed25519Keypair;
use ssh_key::{LineEnding, PrivateKey};
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep, timeout};
use zeroize::Zeroizing;

/// The builder's directory, below the user's home: the user's cache on macOS.
pub(crate) const DIRECTORY: &str = "Library/Caches/belmont/linux-builder";

/// The guest's memory in MiB: room for rustc on six cores.
pub(crate) const MEMORY: u32 = 6144;

/// The guest's cores, and the builds nix runs on it at once.
pub(crate) const CORES: u32 = 6;

/// The port on the Mac's loopback QEMU forwards to the guest's sshd: the profile's default.
const PORT: u16 = 31022;

/// The user nix builds as on the guest, whom the profile trusts.
const USER: &str = "builder";

/// How long the guest has to boot to its sshd.
const BOOT: Duration = Duration::from_mins(5);

/// How long QEMU has to exit after `SIGTERM` before it is killed.
const STOP: Duration = Duration::from_secs(10);

/// How often the guest's sshd is tried while it boots, and how long each try waits.
const POLL: Duration = Duration::from_secs(2);

/// The certificates the guest trusts when this process names none in `NIX_SSL_CERT_FILE`.
const CERTIFICATES: &str = "/etc/ssl/certs/ca-certificates.crt";

/// How many of the console's last lines a builder that fails to boot reports.
const CONSOLE_LINES: usize = 20;

/// The builder of the cluster's nixpkgs for `system`, the Mac's: a directory holding
/// `run-nixos-vm`, QEMU's runner of the guest; `host-key`, the guest's public host key in base64,
/// as a machines entry states it; and `system-features`, the guest's, separated by commas.
const EXPRESSION: &str = r#"{ cluster, system, memory, cores, port }:
let
  pkgs = (builtins.getFlake cluster).inputs.nixpkgs.legacyPackages.${system};
  inherit (pkgs) lib;
  config =
    (pkgs.darwin.linux-builder.override {
      modules = [
        {
          virtualisation.darwin-builder.memorySize = lib.toInt memory;
          virtualisation.darwin-builder.hostPort = lib.toInt port;
          virtualisation.cores = lib.toInt cores;
        }
      ];
    }).nixosConfig;
in
{
  builder = pkgs.runCommandLocal "linux-builder" { } ''
    mkdir $out
    ln -s ${config.system.build.vm}/bin/run-nixos-vm $out/run-nixos-vm
    base64 -w0 < ${config.environment.etc."ssh/ssh_host_ed25519_key.pub".source} > $out/host-key
    echo ${lib.escapeShellArg (lib.concatStringsSep "," config.nix.settings.system-features)} > $out/system-features
  '';
}"#;

/// What [`EXPRESSION`] builds: QEMU's runner of the guest, its host key in base64 and its system
/// features.
struct Runner {
    run: PathBuf,
    host_key: String,
    features: String,
}

impl Output for Runner {
    type Error = anyhow::Error;

    fn from_derivation(derivation: &Derivation<Self>) -> Result<Self> {
        let out = PathBuf::from(derivation.out_path());
        let read = |name: &str| -> Result<String> {
            Ok(fs_err::read_to_string(out.join(name))?.trim().to_owned())
        };
        Ok(Runner {
            run: out.join("run-nixos-vm"),
            host_key: read("host-key")?,
            features: read("system-features")?,
        })
    }
}

/// A running Linux builder: QEMU's process, which is killed when it drops, and the machines entry
/// that names it to nix.
#[derive(Debug)]
pub(crate) struct LinuxBuilder {
    vm: Child,
    machine: String,
}

impl LinuxBuilder {
    /// Builds the Linux builder of `platform`, the Mac's, from the nixpkgs `cluster` evaluates
    /// with, through `daemon`; starts it from [`DIRECTORY`], creating the directory and its key
    /// when absent; and returns once its sshd answers.
    ///
    /// # Errors
    ///
    /// The user's home unknown, the builder failing to evaluate or build, its key failing to
    /// write, QEMU failing to start or exiting, and its sshd silent for [`BOOT`]; the console's
    /// last lines are in the error.
    pub(crate) async fn start(
        cluster: &Cluster<'_>,
        platform: Platform,
        daemon: &mut Daemon,
    ) -> Result<Self> {
        let directory = directory()?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .with_context(|| format!("creating {}", directory.display()))?;
        let runner = Expression::new(EXPRESSION)
            .argstr("cluster", cluster.flake())
            .argstr("system", platform)
            .argstr("memory", MEMORY)
            .argstr("cores", CORES)
            .argstr("port", PORT)
            .evaluate::<Runner>("builder")
            .await
            .context("evaluating the Linux builder")?
            .build(daemon, &directory.join("runner"))
            .await
            .context("building the Linux builder")?;

        let key = directory.join(format!("{USER}_ed25519"));
        let public = key_of(&key)?;
        let keys = FileSystemObject::Directory(BTreeMap::from([(
            format!("{USER}_ed25519.pub").into(),
            FileSystemObject::Regular {
                executable: false,
                contents: public.into_bytes(),
            },
        )]));
        let keys = Tree::add(daemon, &keys)
            .await
            .context("adding the Linux builder's key to the nix store")?;

        // The store image and the shared folders QEMU writes at each start.
        let vm = directory.join("vm");
        match fs_err::remove_dir_all(&vm) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        fs_err::create_dir(&vm)?;
        let console = directory.join("console.log");
        let output = fs_err::File::create(&console)?.into_parts().0;
        #[expect(
            clippy::disallowed_methods,
            reason = "linux_builder alone runs the Linux builder's QEMU"
        )]
        let mut command = Command::new(&runner.run);
        command
            .current_dir(&directory)
            .env("KEYS", PathBuf::from(keys.store_path()))
            .env("TMPDIR", &vm)
            .env("USE_TMPDIR", "1")
            .env("NIX_DISK_IMAGE", directory.join("nixos.qcow2"))
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output)
            .kill_on_drop(true);
        if std::env::var_os("NIX_SSL_CERT_FILE").is_none() {
            command.env("NIX_SSL_CERT_FILE", CERTIFICATES);
        }
        let vm = command
            .spawn()
            .with_context(|| format!("starting {}", runner.run.display()))?;
        let features = if runner.features.is_empty() {
            "-"
        } else {
            &runner.features
        };
        let machine = format!(
            "ssh-ng://{USER}@{}:{PORT} {} {} {CORES} 1 {features} - {}",
            Ipv4Addr::LOCALHOST,
            platform.linux(),
            key.display(),
            runner.host_key
        );
        let mut builder = LinuxBuilder { vm, machine };
        builder.boot(&console).await?;
        Ok(builder)
    }

    /// Waits until the guest's sshd answers, refusing a guest whose QEMU exits and one silent
    /// for [`BOOT`] with the last lines of `console`.
    async fn boot(&mut self, console: &Path) -> Result<()> {
        let started = Instant::now();
        while !sshd().await {
            if let Some(status) = self.vm.try_wait()? {
                bail!(
                    "the Linux builder exited with {status} before its sshd answered:\n{}",
                    tail(console)
                );
            }
            if started.elapsed() > BOOT {
                bail!(
                    "the Linux builder's sshd did not answer within {} s:\n{}",
                    BOOT.as_secs(),
                    tail(console)
                );
            }
            sleep(POLL).await;
        }
        Ok(())
    }

    /// Returns a connection to the local nix daemon whose builds may run on this builder.
    ///
    /// # Errors
    ///
    /// The daemon refusing the connection, and its withholding the trust the `builders` setting
    /// takes.
    pub(crate) async fn daemon(&self) -> Result<Daemon> {
        let mut daemon = Daemon::connect()
            .await
            .context("connecting to the local nix daemon")?;
        daemon
            .set_options([
                ("builders", self.machine.as_str()),
                ("builders-use-substitutes", "true"),
            ])
            .await
            .context("naming the Linux builder to the local nix daemon")?;
        Ok(daemon)
    }

    /// Stops QEMU by its process id: `SIGTERM`, and `SIGKILL` once [`STOP`] has passed. The
    /// directory stays for the next start.
    ///
    /// # Errors
    ///
    /// QEMU failing to be signalled or reaped.
    pub(crate) async fn stop(mut self) -> Result<()> {
        if self.vm.try_wait()?.is_some() {
            return Ok(());
        }
        let pid = self
            .vm
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
            .context("expected the Linux builder's process id, found none")?;
        kill_process(pid, Signal::TERM).context("stopping the Linux builder")?;
        if timeout(STOP, self.vm.wait()).await.is_err() {
            self.vm.kill().await.context("killing the Linux builder")?;
        }
        Ok(())
    }

    /// Deletes [`DIRECTORY`]: the builder's disk, key and runner, once no builder runs from it.
    ///
    /// # Errors
    ///
    /// The user's home unknown, and the directory failing to delete.
    pub(crate) fn discard() -> Result<()> {
        let directory = directory()?;
        match fs_err::remove_dir_all(&directory) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

/// Returns [`DIRECTORY`] under the user's home.
fn directory() -> Result<PathBuf> {
    let home = std::env::home_dir().context("expected the user's home, found none")?;
    Ok(home.join(DIRECTORY))
}

/// Returns the public half of the key at `path`, as an `authorized_keys` line, read from its
/// `.pub` beside it; writes a fresh key there first unless both halves are present.
fn key_of(path: &Path) -> Result<String> {
    let public = path.with_extension("pub");
    if path.exists() && public.exists() {
        return Ok(fs_err::read_to_string(&public)?.trim().to_owned());
    }
    for path in [path, public.as_path()] {
        match fs_err::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    let line = write_key(path)?;
    fs_err::write(&public, format!("{line}\n"))?;
    Ok(line)
}

/// Writes a fresh ed25519 key to `path`, mode 0600, as OpenSSH writes one, and returns its public
/// half as an `authorized_keys` line.
fn write_key(path: &Path) -> Result<String> {
    let mut seed = Zeroizing::new([0; 32]);
    getrandom::fill(seed.as_mut_slice())?;
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
    let private = key.to_openssh(LineEnding::LF)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("writing {}", path.display()))?;
    file.write_all(private.as_bytes())?;
    Ok(key.public_key().to_openssh()?)
}

/// Returns whether an SSH server answers on [`PORT`] of the loopback within [`POLL`]: whether it
/// sends its banner. QEMU accepts on the port before the guest's sshd listens, and closes each
/// connection it cannot forward.
async fn sshd() -> bool {
    let answer = async {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, PORT)).await?;
        let mut banner = [0; 8];
        stream.read_exact(&mut banner).await?;
        Ok::<_, std::io::Error>(banner)
    };
    matches!(timeout(POLL, answer).await, Ok(Ok(banner)) if banner == *b"SSH-2.0-")
}

/// Returns the last [`CONSOLE_LINES`] lines of the console at `path`, or why it failed to read.
fn tail(path: &Path) -> String {
    match fs_err::read_to_string(path) {
        Ok(console) => {
            let lines: Vec<&str> = console.lines().collect();
            lines[lines.len().saturating_sub(CONSOLE_LINES)..].join("\n")
        }
        Err(error) => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A fresh key is its owner's alone, and its public half is one OpenSSH line of its type.
    #[test]
    fn key_is_written_for_its_owner_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("builder_ed25519");
        let public = write_key(&path).expect("the key");
        assert!(public.starts_with("ssh-ed25519 "), "{public}");
        let private = fs_err::read_to_string(&path).expect("the key");
        assert!(private.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----"));
        let mode = fs_err::metadata(&path)
            .expect("the key")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(write_key(&path).is_err(), "a key already there is kept");
    }

    // A key present is the one used again, and a half missing makes a fresh one.
    #[test]
    fn key_is_kept_between_starts() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("builder_ed25519");
        let first = key_of(&path).expect("a fresh key");
        assert_eq!(key_of(&path).expect("the same key"), first);
        fs_err::remove_file(path.with_extension("pub")).expect("half the key");
        assert_ne!(key_of(&path).expect("a fresh key"), first);
    }

    // A console's last lines are reported, the whole of a shorter one.
    #[test]
    fn tail_is_the_consoles_last_lines() {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("console.log");
        let console: Vec<String> = (0..30).map(|line| format!("line {line}")).collect();
        fs_err::write(&path, console.join("\n")).expect("the console");
        assert_eq!(tail(&path), console[10..].join("\n"));
        fs_err::write(&path, "one\ntwo").expect("the console");
        assert_eq!(tail(&path), "one\ntwo");
    }
}
