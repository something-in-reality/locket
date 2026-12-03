//! [`Reach`]: how a verb reaches the locket, by its name and pinned identity: this process's
//! endpoint, bound under a fresh key that the locket's key signs, which each host admits, and the
//! log's id. A verb that reads the locket's file admits the hosts it declares
//! ([`Reach::declared`]).

use std::fmt::Display;
use std::future::Future;
use std::io::Cursor;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context as _, Result};
use declaration::Membership;
use identity::{EndpointId, Host, Id, Name, Root, Seed};
use iroh::Endpoint;
use iroh::endpoint::Builder;
use log::{Log, Offset, Record, Undecoded};
use protocol::admission::Client;
use protocol::{Declaration, Relay};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite};

/// How long a closing endpoint waits for its connections to drain. A connection's close frame
/// leaves as the endpoint closes and its peer answers none; iroh then holds the endpoint through
/// the connection's draining period, whole seconds that delay the verb's exit, which this
/// bounds.
const DRAIN: Duration = Duration::from_millis(100);

/// The locket as a reaching verb reaches it: this process's admission client, which holds its
/// endpoint, and the log's id.
#[derive(Debug)]
pub struct Reach {
    client: Client,
    log: Id<identity::Log>,
}

impl Reach {
    /// Holds `membership`'s identity to the locket seed `root` derives, and binds `endpoint`,
    /// the locket's ([`endpoint`]), under a fresh key, which presents the signature of the
    /// locket's key to each host before connecting to it, and admits `hosts`.
    ///
    /// # Errors
    ///
    /// `root` being other than the root the identity was pinned under, and the endpoint failing
    /// to bind.
    pub async fn new(
        membership: &Membership,
        root: &Seed<Root>,
        hosts: impl IntoIterator<Item = Id<Host>>,
        endpoint: Builder,
    ) -> Result<Reach> {
        let pinned = membership.locket();
        let locket = root.child(membership.name());
        pinned.verify(&locket)?;
        let client = Client::bind(endpoint, &locket, hosts.into_iter().map(EndpointId::from))
            .await
            .context("failed to bind the endpoint")?;
        Ok(Reach {
            client,
            log: pinned.log(),
        })
    }

    /// Binds `endpoint` as [`Reach::new`] binds it for `declaration`'s membership, admitting the
    /// hosts it declares.
    ///
    /// # Errors
    ///
    /// As [`Reach::new`].
    pub async fn declared(
        declaration: &declaration::Locket,
        root: &Seed<Root>,
        endpoint: Builder,
    ) -> Result<Reach> {
        let hosts = declaration.topology().hosts().values().copied();
        Reach::new(&declaration.membership(), root, hosts, endpoint).await
    }

    /// Awaits `verb`, then closes this process's endpoint whatever `verb` returned, so each host
    /// sees its connections close as the process ends, and waits [`DRAIN`] at most for the
    /// endpoint to finish closing. A host holds a connection its peer left open until it times
    /// out, and takes it for a failed one.
    pub async fn close_after<T>(&self, verb: impl Future<Output = T>) -> T {
        let output = verb.await;
        let _ = tokio::time::timeout(DRAIN, self.endpoint().close()).await;
        output
    }

    /// Returns this process's endpoint.
    pub fn endpoint(&self) -> &Endpoint {
        self.client.endpoint()
    }

    /// Returns the locket's log, and its id.
    pub fn log(&self) -> (Log, Id<identity::Log>) {
        (Log::new(self.endpoint().clone(), self.log), self.log)
    }
}

/// Returns the builder of a process's endpoint in the locket `membership` pins: on the relay it
/// pins, or n0's ([`Relay`]).
pub fn endpoint(membership: &Membership) -> Builder {
    Endpoint::builder(Relay::from(membership.locket().relay().cloned()))
}

/// The newest record of the `declaration` topic that this locket skips, with why, while no
/// record it reads is newer: the locket's declaration is then one this process does not act on.
type Skipped = Option<(Offset, String)>;

/// Folds `record` into `skipped`: a record that fails to read is the newest skipped, and one
/// that reads leaves none.
fn skipped(skipped: &mut Skipped, record: Record<Undecoded<Declaration>>) {
    let unread = record.payload.decoded().err();
    *skipped = unread.map(|error| (record.offset, format!("{:#}", anyhow::Error::from(error))));
}

/// Says on standard error when the newest record of `log`'s `declaration` topic is one this
/// locket skips, with its offset and the reason: the hosts that read it act on it, and this
/// process acts on the newest it reads. `at` names the log: its host, or its id.
pub async fn warn_skipped(log: &Log, at: impl Display) -> Result<()> {
    let folded = log
        .fold(skipped)
        .await
        .with_context(|| format!("failed to read the log at `{at}`"))?;
    if let Some((offset, reason)) = &*folded.borrow() {
        eprintln!("declaration {offset} unreadable: {reason}");
        crate::render::advise("update locket");
    }
    Ok(())
}

/// Opens an SSH session as `user` to host `name`, whose seed is `seed`: to a guest of this Mac
/// through its hypervisor when the guest answers there ([`guest`]), and otherwise over iroh
/// through `endpoint`.
///
/// # Errors
///
/// The host failing to answer, its key differing from the derived one, and the user being
/// refused.
pub async fn session(
    endpoint: &Endpoint,
    seed: &Seed<Host>,
    name: &Name,
    user: &str,
) -> Result<ssh::Session> {
    let keys = ssh::Keys::from(seed);
    let connected = match guest(name).await {
        Some(stream) => ssh::Session::connect(stream, &keys, user).await,
        None => match ssh::open(endpoint, seed.id().into()).await {
            Ok(stream) => ssh::Session::connect(stream, &keys, user).await,
            Err(error) => Err(error),
        },
    };
    connected.with_context(|| format!("failed to connect to host `{name}` as `{user}`"))
}

/// The hypervisor's program below the home of the user it runs its guests as, where the Mac's
/// system installs it.
const HYPERVISOR: &str = "Applications/Hypervisor.app/Contents/MacOS/hypervisor";

/// Returns a stream to the sshd of this Mac's guest `name` through its hypervisor, where this
/// machine is a Mac holding the guest's configuration and the guest answers there; otherwise
/// `None`, and the guest is reached over iroh.
async fn guest(
    name: &Name,
) -> Option<impl AsyncRead + AsyncWrite + Unpin + Send + 'static + use<>> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let file = Path::new(build::GUESTS).join(format!("{name}.toml"));
    let home = std::env::home_dir()?;
    if !file.exists() {
        return None;
    }
    hypervisor(&home.join(HYPERVISOR), &file).await
}

/// Returns a stream to the sshd of the guest whose configuration is `file`, which `hypervisor
/// connect` joins over the hypervisor's own channel to the guest, or `None` when it ends or
/// fails before its first byte, as for a guest without the hypervisor's module.
async fn hypervisor(
    hypervisor: &Path,
    file: &Path,
) -> Option<impl AsyncRead + AsyncWrite + Unpin + Send + 'static + use<>> {
    // A hypervisor that fails to start or to answer leaves the guest to iroh.
    let mut child = tokio::process::Command::new(hypervisor)
        .arg("connect")
        .arg(file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let input = child.stdin.take().expect("standard input is piped");
    let mut output = child.stdout.take().expect("standard output is piped");
    let mut first = [0; 1];
    match output.read(&mut first).await {
        Ok(1) => Some(tokio::io::join(Cursor::new(first).chain(output), input)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use expect_test::expect;
    use identity::Format as _;

    use super::*;

    // The newest record of the topic is the skipped one only while it fails to read: a
    // readable record after it leaves none, and a record that fails after a readable one is it.
    #[test]
    fn newest_declaration_that_fails_to_read_is_the_skipped_one() {
        let record = |offset: u64, bytes: &[u8]| Record {
            offset: Offset::from(offset),
            time: "2026-11-18T09:00:00Z".parse().expect("a time"),
            author: identity::SecretKey::from_bytes(&[9; 32]).public(),
            payload: Undecoded::<Declaration>::decode(bytes).expect("bytes as they are"),
        };
        let other_version = [9];
        let mut newest = None;
        skipped(&mut newest, record(3, &other_version));
        assert!(matches!(&newest, Some((offset, _)) if *offset == Offset::from(3)));
        let reason = newest.expect("a skipped record").1;
        expect!["unsupported version 10 of a declaration: expected 1"].assert_eq(&reason);

        let mut newest = Some((Offset::from(3), reason));
        let name: Name = "a".parse().expect("a name");
        let roles = protocol::Roles::new(vec![name.clone()], Vec::new()).expect("the roles");
        let host = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";
        let hosts = BTreeMap::from([(name, host.parse().expect("an id"))]);
        let topology = protocol::Topology::new(hosts, roles).expect("a topology");
        let readable = Declaration::new(topology, BTreeMap::new()).expect("a declaration");
        skipped(&mut newest, record(4, &readable.encode()));
        assert_eq!(newest, None);
    }

    // A guest is reached through its hypervisor when `connect` answers, its first byte kept;
    // one that ends or fails to start before its first byte leaves the guest to iroh.
    #[tokio::test]
    async fn a_guest_answers_through_its_hypervisor_or_not_at_all() {
        use std::os::unix::fs::PermissionsExt as _;
        use tokio::io::AsyncWriteExt as _;

        let dir = tempfile::tempdir().expect("a directory");
        let program = |name: &str, script: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("a script");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("an executable");
            path
        };
        let file = dir.path().join("dev-3.toml");
        let script = format!(
            "test \"$1 $2\" = \"connect {}\" || exit 1; printf guest; cat",
            file.display()
        );
        let answering = program("answering", &script);
        let mut stream = hypervisor(&answering, &file)
            .await
            .expect("an answering guest");
        let silent = program("silent", "exit 1");
        assert!(hypervisor(&silent, &file).await.is_none());
        assert!(
            hypervisor(&dir.path().join("absent"), &file)
                .await
                .is_none()
        );

        stream.write_all(b" and host").await.expect("a write");
        let mut read = [0; 14];
        stream.read_exact(&mut read).await.expect("the output");
        assert_eq!(&read, b"guest and host");
    }
}
