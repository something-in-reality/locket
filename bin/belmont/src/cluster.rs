//! [`Reach`]: the cluster as a reaching verb reaches it, by its name and pinned identity alone:
//! this process's endpoint, bound under a fresh key that the cluster's key signs, which each host
//! admits, and the log's id. [`Cluster`]: the cluster as a declaring verb reaches it,
//! its declaration with its [`Reach`].

use std::fmt::Display;
use std::future::Future;
use std::time::Duration;

use anyhow::{Context as _, Result};
use declaration::Membership;
use identity::{EndpointId, Host, Id, Name, Root, Seed};
use iroh::Endpoint;
use iroh::endpoint::Builder;
use log::{Log, Offset, Record, Undecoded};
use protocol::admission::Client;
use protocol::{Declaration, Relay};

use crate::settings::{Settings, Source};

/// How long a closing endpoint waits for its connections to drain. A connection's close frame
/// leaves as the endpoint closes and its peer answers none; iroh then holds the endpoint through
/// the connection's draining period, whole seconds that delay the verb's exit, which this
/// bounds.
const DRAIN: Duration = Duration::from_millis(100);

/// The cluster as a reaching verb reaches it: the cluster's seed, this process's
/// admission client, which holds its endpoint, and the log's id.
#[derive(Debug)]
pub(crate) struct Reach {
    cluster: Seed<identity::Cluster>,
    client: Client,
    log: Id<identity::Log>,
}

impl Reach {
    /// Finds the cluster as [`Settings::source`] does, then reads the root seed and binds as
    /// [`Reach::new`] binds, admitting no host.
    pub(crate) async fn open(settings: &Settings) -> Result<Reach> {
        Reach::at(settings, &settings.source()?).await
    }

    /// Reads the root seed and binds as [`Reach::open`] does, for the cluster at `source`.
    pub(crate) async fn at(settings: &Settings, source: &Source) -> Result<Reach> {
        let root = settings.root()?;
        let membership = source.membership(&root)?;
        let endpoint = endpoint(&membership);
        Reach::new(&membership, &root, [], endpoint).await
    }

    /// Holds `membership`'s identity to the cluster seed `root` derives, and binds `endpoint`,
    /// the cluster's ([`endpoint`]), under a fresh key, which presents the signature of the
    /// cluster's key to each host before connecting to it, and admits `hosts`.
    ///
    /// # Errors
    ///
    /// `root` being other than the root the identity was pinned under, and the endpoint failing
    /// to bind.
    pub(crate) async fn new(
        membership: &Membership,
        root: &Seed<Root>,
        hosts: impl IntoIterator<Item = Id<Host>>,
        endpoint: Builder,
    ) -> Result<Reach> {
        let pinned = membership.cluster();
        let cluster = root.child(membership.name());
        pinned.verify(&cluster)?;
        let client = Client::bind(endpoint, &cluster, hosts.into_iter().map(EndpointId::from))
            .await
            .context("failed to bind the endpoint")?;
        Ok(Reach {
            cluster,
            client,
            log: pinned.log(),
        })
    }

    /// Returns the id of the cluster's host `name`, which derives from the cluster's seed.
    pub(crate) fn host(&self, name: &Name) -> Id<Host> {
        self.cluster.child(name).id()
    }

    /// Awaits `verb`, then closes this process's endpoint whatever `verb` returned, so each host
    /// sees its connections close as the process ends, and waits [`DRAIN`] at most for the
    /// endpoint to finish closing. A host holds a connection its peer left open until it times
    /// out, and takes it for a failed one.
    pub(crate) async fn close_after<T>(&self, verb: impl Future<Output = T>) -> T {
        let output = verb.await;
        let _ = tokio::time::timeout(DRAIN, self.endpoint().close()).await;
        output
    }

    /// Returns this process's endpoint.
    pub(crate) fn endpoint(&self) -> &Endpoint {
        self.client.endpoint()
    }

    /// Returns the cluster's log, and its id.
    pub(crate) fn log(&self) -> (Log, Id<identity::Log>) {
        (Log::new(self.endpoint().clone(), self.log), self.log)
    }
}

/// The cluster as a declaring verb reaches it: its declaration, and its [`Reach`].
#[derive(Debug)]
pub(crate) struct Cluster {
    pub(crate) declaration: declaration::Declaration,
    reach: Reach,
}

impl Cluster {
    /// Binds `endpoint` as [`Reach::new`] binds it for the declaration's membership, admitting the
    /// hosts the declaration names.
    pub(crate) async fn new(
        declaration: declaration::Declaration,
        root: &Seed<Root>,
        endpoint: Builder,
    ) -> Result<Cluster> {
        let hosts = declaration.topology().hosts().values().copied();
        let reach = Reach::new(&declaration.membership(), root, hosts, endpoint).await?;
        Ok(Cluster { declaration, reach })
    }

    /// Awaits `verb`, then closes this process's endpoint, as [`Reach::close_after`] does.
    pub(crate) async fn close_after<T>(&self, verb: impl Future<Output = T>) -> T {
        self.reach.close_after(verb).await
    }

    /// Returns this process's endpoint.
    pub(crate) fn endpoint(&self) -> &Endpoint {
        self.reach.endpoint()
    }

    /// Returns the cluster's log, and the name of the host that holds it.
    pub(crate) fn log(&self) -> (Log, Name) {
        let (log, _) = self.reach.log();
        (log, self.declaration.topology().roles().log().clone())
    }
}

/// Returns the builder of a process's endpoint in the cluster `membership` pins: on the relay it
/// pins, or n0's ([`Relay`]).
pub(crate) fn endpoint(membership: &Membership) -> Builder {
    Endpoint::builder(Relay::from(membership.cluster().relay().cloned()))
}

/// The newest record of the `declaration` topic that this belmont skips, with why, while no
/// record it reads is newer: the cluster's declaration is then one this process does not act on.
type Skipped = Option<(Offset, String)>;

/// Folds `record` into `skipped`: a record that fails to read is the newest skipped, and one
/// that reads leaves none.
fn skipped(skipped: &mut Skipped, record: Record<Undecoded<Declaration>>) {
    let unread = record.payload.decoded().err();
    *skipped = unread.map(|error| (record.offset, format!("{:#}", anyhow::Error::from(error))));
}

/// Says on standard error when the newest record of `log`'s `declaration` topic is one this
/// belmont skips, with its offset and the reason: the hosts that read it act on it, and this
/// process acts on the newest it reads. `at` names the log: its host, or its id.
pub(crate) async fn warn_skipped(log: &Log, at: impl Display) -> Result<()> {
    let folded = log
        .fold(skipped)
        .await
        .with_context(|| format!("failed to read the log at `{at}`"))?;
    if let Some((offset, reason)) = &*folded.borrow() {
        eprintln!("declaration {offset} unreadable: {reason}; update belmont");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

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
        assert!(reason.contains("version"), "{reason}");

        let mut newest = Some((Offset::from(3), reason));
        let name: Name = "a".parse().expect("a name");
        let roles = protocol::Roles::new(name.clone(), Vec::new(), Vec::new()).expect("the roles");
        let host = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";
        let hosts = BTreeMap::from([(name, host.parse().expect("an id"))]);
        let topology = protocol::Topology::new(hosts, roles).expect("a topology");
        let readable = Declaration::new(topology, BTreeMap::new()).expect("a declaration");
        skipped(&mut newest, record(4, &readable.encode()));
        assert_eq!(newest, None);
    }
}
