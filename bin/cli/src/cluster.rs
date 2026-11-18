//! [`Cluster`]: the cluster as `belmont` reaches it: its declaration, and this process's endpoint,
//! bound under a fresh key that the cluster's key signs, which each host admits.

use std::collections::BTreeSet;
use std::fmt::Display;
use std::future::Future;

use anyhow::{Context as _, Result, anyhow};
use identity::{EndpointId, Name, Root, Seed};
use iroh::Endpoint;
use log::{ANSWER, Log, Offset, Record, Undecoded};
use protocol::admission::Client;
use protocol::{Declaration, Relay};

use crate::settings::Settings;

/// The cluster as `belmont` reaches it: its declaration, and this process's admission client,
/// which holds its endpoint.
#[derive(Debug)]
pub(crate) struct Cluster {
    pub(crate) declaration: lock::Declaration,
    client: Client,
}

impl Cluster {
    /// Reads the root seed and opens the declaration `settings` names, resolving what
    /// `cluster.lock` lacks, then binds as [`Cluster::new`] binds.
    pub(crate) async fn open(settings: &Settings) -> Result<Cluster> {
        let root = settings.root()?;
        let declaration = settings.declaration(&root, &BTreeSet::new()).await?;
        Cluster::new(declaration, &root).await
    }

    /// Binds an endpoint under a fresh key, on the relay the declaration states or n0's, which
    /// presents the signature of the cluster's key `root` derives to each host before connecting
    /// to it, and admits the hosts the declaration names.
    pub(crate) async fn new(declaration: lock::Declaration, root: &Seed<Root>) -> Result<Cluster> {
        let cluster = root.child(declaration.name());
        let hosts = declaration.topology().hosts().values().copied();
        let builder = Endpoint::builder(Relay::from(declaration.relay().cloned()));
        let client = Client::bind(builder, &cluster, hosts.map(EndpointId::from))
            .await
            .context("binding this process's endpoint")?;
        Ok(Cluster {
            declaration,
            client,
        })
    }

    /// Awaits `verb`, then closes this process's endpoint whatever `verb` returned, so each host
    /// sees its connections close as the process ends. A host holds a connection its peer left
    /// open until it times out, and takes it for a failed one.
    pub(crate) async fn close_after<T>(&self, verb: impl Future<Output = T>) -> T {
        let output = verb.await;
        self.endpoint().close().await;
        output
    }

    /// Returns this process's endpoint.
    pub(crate) fn endpoint(&self) -> &Endpoint {
        self.client.endpoint()
    }

    /// Returns the cluster's log, and the name of the host that holds it.
    pub(crate) fn log(&self) -> (Log<identity::Cluster>, Name) {
        let topology = self.declaration.topology();
        let name = topology.roles().log().clone();
        let id = topology.hosts()[&name];
        (Log::new(self.endpoint().clone(), id), name)
    }
}

/// Awaits `future` for the log's bound, [`ANSWER`], which is `belmont`'s for every host, and
/// refuses with `host` named when it takes longer.
pub(crate) async fn answer<T>(host: impl Display, future: impl Future<Output = T>) -> Result<T> {
    tokio::time::timeout(ANSWER, future)
        .await
        .map_err(|_| anyhow!("{host} did not answer within {} s", ANSWER.as_secs()))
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
/// process acts on the newest it reads. `host` names the log's host.
pub(crate) async fn warn_skipped(log: &Log<identity::Cluster>, host: impl Display) -> Result<()> {
    let folded = answer(host, log.fold(skipped)).await??;
    if let Some((offset, reason)) = &*folded.borrow() {
        eprintln!(
            "the newest record of `declaration`, at offset {offset}, is skipped: {reason}; this \
             belmont acts on the newest `Declaration` it reads, and a host that reads the \
             skipped one acts on that"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use identity::Format as _;

    use super::*;

    // `belmont` waits for a host as long as the log's client waits for the log, and no longer.
    #[tokio::test(start_paused = true)]
    async fn answer_waits_the_logs_bound() {
        let started = tokio::time::Instant::now();
        let refused = answer("the log's host `a`", std::future::pending::<()>()).await;
        assert_eq!(started.elapsed(), ANSWER);
        let refused = refused
            .expect_err("a host that does not answer")
            .to_string();
        assert_eq!(refused, "the log's host `a` did not answer within 30 s");
    }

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
        let hosts = std::collections::BTreeMap::from([(name, host.parse().expect("an id"))]);
        let topology = protocol::Topology::new(hosts, roles).expect("a topology");
        let readable =
            Declaration::new(topology, std::collections::BTreeMap::new()).expect("a declaration");
        skipped(&mut newest, record(4, &readable.encode()));
        assert_eq!(newest, None);
    }
}
