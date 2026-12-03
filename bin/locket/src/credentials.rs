//! Each NixOS host's credential held to the one the declaration derives: `diff` has each host
//! compare the credential at its [`PATH`] with the derived one, and `deploy` has each host whose
//! credential differs write the derived one there and restart its process, which reads it at
//! start. Each runs over an SSH session as root, as `locket ssh root@<host>` opens it. The
//! credential crosses only the command's standard input: the host compares and writes it, and
//! neither side prints it.
//!
//! A host that cannot be reached is listed, and the next `deploy` checks it again.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use declaration::{Class, Locket};
use futures_util::future::{self, BoxFuture, FutureExt as _};
use identity::{Name, Root, Seed};
use iroh::Endpoint;
use zeroize::Zeroizing;

/// The credential's path on a NixOS host: [`identity::Credential::NAME`] at the root of its ESP,
/// which systemd hands `locket.service`.
const PATH: &str = "/boot/locket";

/// The longest one host takes to answer a command, its connection included.
const ANSWER: Duration = Duration::from_secs(30);

/// What a host holds of its credential, against the one the declaration derives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Held {
    /// The credential the declaration derives.
    Same,
    /// Another credential, which `deploy` rewrites.
    Differs,
    /// Unknown: the host did not answer, for the reason given.
    Unreached(String),
}

/// How a command reaches a host: runs `argv` on the host as root with the input given, and
/// returns its exit code.
type Remote = Box<
    dyn Fn(&Name, Vec<String>, Zeroizing<Vec<u8>>) -> BoxFuture<'static, Result<u8>> + Send + Sync,
>;

/// The credentials of a declaration's NixOS hosts, under the root seed, and how each host is
/// reached.
pub(crate) struct Credentials<'a> {
    declaration: &'a Locket,
    root: &'a Seed<Root>,
    remote: Remote,
    path: String,
}

impl<'a> Credentials<'a> {
    /// Returns the credentials of `declaration`'s NixOS hosts under `root`, each host reached as
    /// root over an SSH session through `endpoint`.
    pub(crate) fn new(declaration: &'a Locket, root: &'a Seed<Root>, endpoint: Endpoint) -> Self {
        let locket = Arc::new(root.child(declaration.name()));
        let remote = move |host: &Name, argv: Vec<String>, input: Zeroizing<Vec<u8>>| {
            let (locket, endpoint, host) = (Arc::clone(&locket), endpoint.clone(), host.clone());
            async move {
                let seed = locket.child(&host);
                let session = crate::ssh::session(&endpoint, &seed, &host, "root").await?;
                let sink = tokio::io::sink;
                let exit = session.exec(&argv, &input[..], sink(), sink()).await;
                // The command has ended: a connection that fails to close carries nothing more.
                let _ = session.close().await;
                let exit =
                    exit.with_context(|| format!("failed to run a command on host `{host}`"))?;
                Ok(exit.code())
            }
            .boxed()
        };
        Credentials {
            declaration,
            root,
            remote: Box::new(remote),
            path: PATH.to_owned(),
        }
    }

    /// Returns the credentials of `declaration`'s NixOS hosts under `root`, which each host
    /// answers it holds: a locket whose hosts are not reached over ssh.
    #[cfg(test)]
    pub(crate) fn held(declaration: &'a Locket, root: &'a Seed<Root>) -> Self {
        let remote = |_: &Name, _: Vec<String>, _: Zeroizing<Vec<u8>>| async { Ok(0) }.boxed();
        Credentials {
            declaration,
            root,
            remote: Box::new(remote),
            path: PATH.to_owned(),
        }
    }

    /// Asks each NixOS host of `hosts` at once whether it holds the credential the declaration
    /// derives for it: `cmp` of the derived credential, on standard input, with the one at
    /// [`PATH`]. A host with no file there holds a different one.
    pub(crate) async fn check(&self, hosts: &[Name]) -> BTreeMap<Name, Held> {
        let hosts = self
            .declaration
            .hosts()
            .filter(|host| host.class() == Class::Nixos && hosts.contains(host.name()));
        let checks = hosts.map(|host| async move {
            let held = match self.compare(host.name()).await {
                Ok(0) => Held::Same,
                Ok(1) => Held::Differs,
                Ok(code) => Held::Unreached(format!("`cmp` exited {code}")),
                Err(error) => Held::Unreached(format!("{error:#}")),
            };
            (host.name().clone(), held)
        });
        future::join_all(checks).await.into_iter().collect()
    }

    /// Checks each NixOS host of `hosts` as [`Credentials::check`] does, and again each second
    /// those unreached, until each is reached or [`ANSWER`] passes: a guest its hypervisor has
    /// just started answers once it boots.
    pub(crate) async fn check_booting(&self, hosts: &[Name]) -> BTreeMap<Name, Held> {
        let deadline = tokio::time::Instant::now() + ANSWER;
        let mut checked = self.check(hosts).await;
        loop {
            let unreached: Vec<Name> = (checked.iter())
                .filter(|(_, held)| matches!(held, Held::Unreached(_)))
                .map(|(host, _)| host.clone())
                .collect();
            if unreached.is_empty() || tokio::time::Instant::now() >= deadline {
                return checked;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            checked.extend(self.check(&unreached).await);
        }
    }

    /// Runs `cmp` of standard input with the file at [`PATH`] on `host`. With no file there it
    /// reads standard input to its end and exits 1.
    async fn compare(&self, host: &Name) -> Result<u8> {
        let path = shlex::try_quote(&self.path)?;
        let script =
            format!("if test -e {path}; then cmp -s - {path}; else cat > /dev/null; exit 1; fi");
        let argv = ["sh", "-c", &script].map(str::to_owned);
        self.run(host, &argv).await
    }

    /// Has `host` write the credential the declaration derives for it to [`PATH`], through a
    /// file beside it that is synced and renamed over it, and then restart `locket.service`,
    /// a second after the command returns, so the connection that asked it ends first.
    ///
    /// # Errors
    ///
    /// The credential failing to derive, the host failing to answer, and either command failing.
    pub(crate) async fn write(&self, host: &Name) -> Result<()> {
        let path = shlex::try_quote(&self.path)?;
        let script = format!(
            "cat > {path}.new && sync {path}.new && mv -f {path}.new {path} \
             && systemd-run --on-active=1 systemctl restart locket.service"
        );
        let argv = ["sh", "-c", &script].map(str::to_owned);
        match self.run(host, &argv).await? {
            0 => Ok(()),
            code => bail!("failed to write credential: exited {code}"),
        }
    }

    /// Runs `argv` on `host` with the credential the declaration derives for it on standard
    /// input, and returns its exit code, within [`ANSWER`].
    async fn run(&self, host: &Name, argv: &[String]) -> Result<u8> {
        let credential = self
            .declaration
            .credential(self.root, self.declaration.host(host)?)?;
        let answered = (self.remote)(host, argv.to_vec(), credential.to_bytes());
        tokio::time::timeout(ANSWER, answered)
            .await
            .with_context(|| format!("host `{host}` did not answer within {ANSWER:?}"))?
    }
}

impl std::fmt::Debug for Credentials<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;

    use super::*;

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    /// Runs `argv` here as a host's shell runs it, with `input` on standard input and `path` as
    /// `PATH`, and returns its exit code.
    async fn local(argv: &[String], input: &[u8], path: &str) -> Result<u8> {
        use std::process::Stdio;
        use tokio::io::AsyncWriteExt as _;

        let mut child = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(shlex::try_join(argv.iter().map(String::as_str))?)
            .env("PATH", path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let mut stdin = child.stdin.take().expect("standard input is piped");
        stdin.write_all(input).await?;
        drop(stdin);
        let status = child.wait().await?;
        Ok(u8::try_from(
            status.code().context("a signal ended the command")?,
        )?)
    }

    /// Opens, under `root`, a declaration in `dir` of two NixOS hosts, `a` and `b`, and a Mac
    /// that holds the log.
    fn declaration(dir: &Path, root: &Seed<Root>) -> Locket {
        let clusters = dir.join("chain");
        fs_err::create_dir_all(&clusters).expect("the clusters' directory");
        let file = clusters.join("dev.toml");
        let text = r#"
            [locket]
            nixpkgs = "github:NixOS/nixpkgs/nixos-unstable"
            nix-darwin = "github:nix-darwin/nix-darwin"
            [roles]
            store = ["laptop"]
            builder = ["a"]
            [hosts.a]
            system = "x86_64-linux"
            [hosts.b]
            system = "x86_64-linux"
            [hosts.laptop]
            system = "aarch64-darwin"
        "#;
        fs_err::write(&file, text).expect("the locket's file");
        Locket::open(&file, root).expect("the declaration")
    }

    // A host whose credential differs is told so, and once it has written the derived one, which
    // restarts its process, holds it; a host that does not answer is unreached; a Mac has no
    // credential, and a host not named is not asked.
    #[tokio::test]
    async fn a_differing_credential_is_rewritten_and_its_process_restarted() {
        let dir = tempfile::tempdir().expect("a directory");
        let root = Seed::<Root>::generate();
        let declaration = declaration(dir.path(), &root);
        let bin = dir.path().join("bin");
        fs_err::create_dir_all(&bin).expect("a directory");
        let restarts = dir.path().join("restarts");
        let systemd_run = bin.join("systemd-run");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\n",
            restarts.display()
        );
        fs_err::write(&systemd_run, script).expect("systemd-run");
        fs_err::set_permissions(&systemd_run, std::fs::Permissions::from_mode(0o755))
            .expect("an executable");
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let remote = move |host: &Name, argv: Vec<String>, input: Zeroizing<Vec<u8>>| {
            let (host, path) = (host.clone(), path.clone());
            async move {
                if host.as_str() != "a" {
                    bail!("failed to connect to host `{host}`");
                }
                local(&argv, &input, &path).await
            }
            .boxed()
        };
        let held = dir.path().join("locket");
        let credentials = Credentials {
            declaration: &declaration,
            root: &root,
            remote: Box::new(remote),
            path: held.to_str().expect("UTF-8").to_owned(),
        };

        let checked = credentials.check(&[name("a")]).await;
        assert_eq!(checked, BTreeMap::from([(name("a"), Held::Differs)]));
        fs_err::write(&held, "stale").expect("a credential");

        let checked = credentials
            .check(&[name("a"), name("b"), name("laptop")])
            .await;
        let hosts: Vec<&str> = checked.keys().map(Name::as_str).collect();
        assert_eq!(hosts, ["a", "b"]);
        assert_eq!(checked[&name("a")], Held::Differs);
        assert!(
            matches!(&checked[&name("b")], Held::Unreached(why) if why.contains("host `b`")),
            "{checked:?}"
        );
        assert!(!restarts.exists());

        credentials.write(&name("a")).await.expect("the write");
        let host = declaration.host(&name("a")).expect("the host");
        let derived = declaration.credential(&root, host).expect("a credential");
        assert_eq!(
            fs_err::read(&held).expect("the credential"),
            *derived.to_bytes()
        );
        assert_eq!(
            fs_err::read_to_string(&restarts).expect("the restart"),
            "--on-active=1 systemctl restart locket.service\n"
        );
        let checked = credentials.check(&[name("a")]).await;
        assert_eq!(checked, BTreeMap::from([(name("a"), Held::Same)]));
    }

    // A guest its hypervisor has just started is unreached until it boots; checked as it boots,
    // it is reached once it answers.
    #[tokio::test]
    async fn a_booting_host_is_checked_until_it_answers() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().expect("a directory");
        let root = Seed::<Root>::generate();
        let declaration = declaration(dir.path(), &root);
        let attempts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&attempts);
        let remote = move |host: &Name, _: Vec<String>, _: Zeroizing<Vec<u8>>| {
            let unreached = counted.fetch_add(1, Ordering::SeqCst) == 0;
            let host = host.clone();
            async move {
                if unreached {
                    bail!("failed to connect to host `{host}`");
                }
                Ok(0)
            }
            .boxed()
        };
        let credentials = Credentials {
            declaration: &declaration,
            root: &root,
            remote: Box::new(remote),
            path: PATH.to_owned(),
        };
        let checked = credentials.check_booting(&[name("a")]).await;
        assert_eq!(checked, BTreeMap::from([(name("a"), Held::Same)]));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }
}
