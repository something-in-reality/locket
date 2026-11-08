//! The builder role: following infra's main, and appending a `Deploy` for each host whose system
//! moved, with the closure that holds it.
//!
//! The loop is level-triggered: each change to the `Deploy` fold and each poll of infra's head
//! runs a pass over both, and a pass whose head and fold match the last one that completed
//! decides nothing new and is skipped. A head the root did not sign, or that leaves the newest
//! deployed commit behind, completes a pass that builds nothing, until the head moves.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use build::Cluster;
use identity::{Credential, Host, Id, Name, ReadKey, Root};
use iroh_blobs::api::TempTag;
use lock::role::Builder as Inputs;
use lock::{ObjectId, Remote, Repositories, Repository, Revision};
use log::{Log, Offset, Record, Writer};
use nix::{Daemon, StorePath};
use object::Closure;
use object::server::Store;
use protocol::Deploy;
use tokio::time::MissedTickBehavior;
use tracing::{info, warn};

/// How often the builder polls infra's head.
const POLL: Duration = Duration::from_secs(30);

/// The branch the builder follows.
const MAIN: &str = "main";

/// Returns whether `host`'s system moved: its newest `Deploy` in `deploys` names another system
/// than the one `out_path` builds, or there is none.
///
/// `deploys` holds the topic's records in the log's order.
pub(crate) fn changed(deploys: &[Record<Deploy>], host: Id<Host>, out_path: &StorePath) -> bool {
    deploys
        .iter()
        .rev()
        .find(|record| record.payload.host == host)
        .is_none_or(|record| record.payload.system.store_path() != out_path)
}

/// The builder: infra's and belmont's bare clones and how to fetch them, the root that signs what
/// it builds, the cluster it builds, where each host's system is rooted, and the store its
/// closures enter.
#[derive(Debug)]
pub(crate) struct Builder {
    infra: Repository,
    belmont: Repository,
    remotes: Repositories<Remote>,
    keys: Repositories<ReadKey>,
    root: Id<Root>,
    cluster: Name,
    roots: PathBuf,
    store: Store,
}

impl Builder {
    /// Returns the builder of `inputs`, the builder's role on this host, keeping its repositories
    /// and roots in `dir`, opening its read keys with `credential`'s seed, and adding closures to
    /// `store`.
    ///
    /// # Errors
    ///
    /// A read key that fails to open or decode, and a repository or directory that fails to open.
    pub(crate) fn new(
        dir: &Path,
        inputs: &Inputs,
        credential: &Credential,
        store: Store,
    ) -> Result<Builder> {
        let open = |copy: &lock::placement::SealedCopy| -> Result<ReadKey> {
            let parts = copy.associated_data.each_ref().map(String::as_bytes);
            let key = credential.seed().open(&parts, &copy.sealed)?;
            Ok(ReadKey::try_from(key.as_slice())?)
        };
        let keys = Repositories {
            infra: open(&inputs.read_keys.infra).context("opening infra's read key")?,
            belmont: open(&inputs.read_keys.belmont).context("opening belmont's read key")?,
        };
        let roots = dir.join("roots");
        fs_err::create_dir_all(&roots)?;
        Ok(Builder {
            infra: Repository::init_bare(dir.join("infra"))?,
            belmont: Repository::init_bare(dir.join("belmont"))?,
            remotes: inputs.repositories.clone(),
            keys,
            root: credential.root(),
            cluster: credential.names().cluster.clone(),
            roots,
            store,
        })
    }

    /// Follows infra's main and the `Deploy` fold of `log`, forever. A pass that fails is logged,
    /// a refused head among them, and the next poll or change runs another.
    ///
    /// # Errors
    ///
    /// The fold or the writer failing to open, and the fold ending.
    pub(crate) async fn run(self, log: Log) -> Result<Infallible> {
        let mut deploys = log.fold::<Deploy, Vec<Record<Deploy>>>().await?;
        let mut writer = log.writer::<Deploy>().await?;
        let mut tags = BTreeMap::new();
        let mut passed = None;
        let mut poll = tokio::time::interval(POLL);
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = poll.tick() => {}
                changed = deploys.changed() => changed?,
            }
            let deployed = deploys.borrow_and_update().clone();
            let head = match self.head().await {
                Ok(head) => head,
                Err(error) => {
                    warn!(error = format!("{error:#}"), "fetching infra's head");
                    continue;
                }
            };
            let inputs = (head, deployed.last().map(|record| record.offset));
            if passed == Some(inputs) {
                continue;
            }
            match self.pass(head, &deployed, &mut writer, &mut tags).await {
                Ok(appended) => {
                    passed = Some(inputs);
                    if let Some(offset) = appended {
                        deploys
                            .wait_for(|deploys| {
                                deploys.last().is_some_and(|record| record.offset >= offset)
                            })
                            .await?;
                    }
                }
                Err(error) => warn!(%head, error = format!("{error:#}"), "building infra's head"),
            }
        }
    }

    /// Fetches infra's main, and returns its head.
    async fn head(&self) -> Result<ObjectId> {
        let main = Revision::branch(MAIN)?;
        Ok(self
            .infra
            .fetch(&self.remotes.infra, &self.keys.infra, &main)
            .await?)
    }

    /// Builds each host whose system moved at `head`, once the root's signature and the ancestry
    /// of the newest deployed commit accept it, and appends its `Deploy`. A refused head is logged,
    /// and decides nothing. Each closure's tag stays in `tags` until its host's next closure.
    /// Returns the offset of the last `Deploy` appended.
    async fn pass(
        &self,
        head: ObjectId,
        deployed: &[Record<Deploy>],
        writer: &mut Writer<Deploy>,
        tags: &mut BTreeMap<Id<Host>, TempTag>,
    ) -> Result<Option<Offset>> {
        let deployed_commit = deployed.last().map(|record| record.payload.commit);
        let commit = match self.infra.verify(head, self.root, deployed_commit) {
            Ok(commit) => commit,
            Err(error) => {
                warn!(%head, error = format!("{error:#}"), "refusing infra's head");
                return Ok(None);
            }
        };
        let mut daemon = Daemon::connect().await?;
        let cluster = Cluster::new(
            commit,
            &self.cluster,
            &self.belmont,
            &self.keys.belmont,
            &mut daemon,
        )
        .await?;
        let mut appended = None;
        for host in cluster.declaration().hosts() {
            let derivation = cluster.system(host).await?;
            if !changed(deployed, host.id(), derivation.out_path()) {
                continue;
            }
            let out_link = self.roots.join(host.name().as_str());
            let system = derivation.build(&mut daemon, &out_link).await?;
            let tag = self.store.add(&system, &mut daemon).await?;
            let closure = Closure::from(tag.hash());
            info!(host = %host.name(), %system, %closure, "deploying");
            let deploy = Deploy {
                host: host.id(),
                commit: commit.id(),
                system,
                closure,
            };
            appended = Some(writer.append(&deploy).await?);
            tags.insert(host.id(), tag);
        }
        Ok(appended)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::Replay;

    // The recorded log's builder decisions: each host's newest deploy decides whether an
    // evaluated system moved.
    #[test]
    fn changed_replays_to_the_known_answer() {
        let replay = Replay::read();
        let deploys = replay.deploys();
        for evaluation in &replay.decisions.changed {
            assert_eq!(
                changed(&deploys, evaluation.host, &evaluation.out_path),
                evaluation.changed,
                "{evaluation:?}"
            );
        }
    }
}
