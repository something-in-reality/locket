//! One pass: watch main, resolve the revision the log records, derive which
//! of the cluster's hosts are out of date, and build them. Level-triggered
//! and stateless: a pass acts on the fold and on its own reading of the
//! remote, never on what a previous pass remembered, so a torn-down round
//! re-derives rather than resuming.

use belmont_log::Log;
use identity::{EndpointId, Name};
use protocol::{Deploy, Event, Hash, Head, Refusal, Report, Rev, Topology, build::Outcome};
use tokio::sync::mpsc::channel;
use tracing::{info, warn};

use crate::edge::{Realised, Resolved};
use crate::error::{Error, Result};
use crate::state::Shared;
use crate::{BACKLOG, Builder};

/// The host one pass is building: the revision it resolved, the host itself,
/// and what the two derive: the endpoint every record about it names, the
/// digest of its build input, and the topology every instruction of this
/// revision carries.
struct Subject<'a> {
    /// The revision this pass resolved, and the declaration it holds.
    resolved: &'a Resolved,
    /// The host being built.
    host: &'a Name,
    /// Its endpoint, from the card the lock carries.
    endpoint: EndpointId,
    /// The digest of what it builds from.
    digest: Hash,
    /// Where the cluster's services are and who the cluster is, at this
    /// revision. The same value for every host of one pass.
    topology: &'a Topology,
}

/// Returns the topology every instruction of `lock`'s revision carries.
///
/// The member list is the whole cluster, and it is the one part of the
/// declaration that reaches no host's build digest: it travels on this record
/// or on nothing.
fn topology(declaration: &lock::Lock) -> Topology {
    let services = declaration.to_topology();
    Topology {
        log: services.log,
        object: services.object,
        member: declaration.members(),
    }
}

impl Builder {
    /// Runs one pass over the cluster's declaration.
    ///
    /// The pass reads the fold and never writes it: every decision it takes is
    /// derived from the records the fold has read, and every record it
    /// publishes comes back through that fold.
    pub(crate) async fn pass(&self, state: &Shared, publisher: &Log) -> Result<()> {
        self.watch(state, publisher).await;

        let (rev, refused) = {
            let state = state.read().expect("the builder's state");
            let Some(rev) = state.head_rev().copied() else {
                return Ok(());
            };
            (rev, state.refused(&rev))
        };
        // A refused revision heals when the repo does: the fold knows the
        // refusal is already published, and nothing retries until main moves.
        if refused {
            return Ok(());
        }
        let resolved = match self.edge.resolve(&rev).await {
            Ok(resolved) => resolved,
            // A fetch reaches the network, nix and a store write, so a failure
            // there is a blip and no record: the next tick fetches again, at the
            // revision main is still sitting on. A refusal is permanent until
            // the repo moves, and pacing a blip as one would strand that
            // revision for good.
            Err(e @ Error::Fetch(_)) => {
                warn!(
                    %rev,
                    error = &e as &dyn std::error::Error,
                    "the revision was not fetched; the next tick fetches it again"
                );
                return Ok(());
            }
            Err(e) => return self.refuse(&rev, &e, publisher).await,
        };
        // The roots of hosts this revision no longer declares, released. A
        // roots directory that cannot be read costs a release, never a pass.
        if let Err(e) = self.edge.release(&resolved.lock) {
            warn!(
                error = &e as &dyn std::error::Error,
                "releasing the build roots"
            );
        }

        let topology = topology(&resolved.lock);
        for (host, declared) in resolved.lock.hosts() {
            let digest = match resolved.lock.digest(host) {
                Ok(digest) => digest,
                Err(e) => {
                    warn!(%host, error = &e as &dyn std::error::Error, "the host has no build input");
                    continue;
                }
            };
            let subject = Subject {
                resolved: &resolved,
                host,
                endpoint: declared.identity,
                digest,
                topology: &topology,
            };
            // Done is the instruction the log already carries: this digest,
            // and the topology this declaration derives with it.
            let instructed = {
                let state = state.read().expect("the builder's state");
                match state.instructed(&subject.endpoint) {
                    Some(deploy) if deploy.digest == digest => Some(deploy.clone()),
                    Some(_) | None => None,
                }
            };
            if let Some(deploy) = instructed {
                if deploy.topology.as_ref() != Some(&topology)
                    && let Err(e) = self.revise(&deploy, &topology, publisher).await
                {
                    warn!(%host, error = &e as &dyn std::error::Error, "the instruction was not refreshed");
                }
                continue;
            }
            if !state.read().expect("the builder's state").due(&digest) {
                continue;
            }
            // One host's failure is one host's: the record is on the log, the
            // retry is derived from it, and the cluster is never frozen by one
            // broken subject.
            if let Err(e) = self.generation(&subject, publisher).await {
                warn!(%host, error = &e as &dyn std::error::Error, "the host did not deploy");
            }
        }
        Ok(())
    }

    /// Republishes `deploy` carrying `topology`, the generation unchanged.
    ///
    /// The digest is current, so the closure is built and this record already
    /// names its bytes: what the declaration moved is the topology, and it
    /// reaches the fleet as the same instruction with the current one. No
    /// rebuild, no ingest, one record, which is what makes a host removed from
    /// the declaration lose its admission: the member list is the one part of a
    /// declaration that moves no digest.
    ///
    /// Bridge: the protocol pass owns whether a `Deploy` carries topology at
    /// all, and re-derives this with that ruling.
    async fn revise(&self, deploy: &Deploy, topology: &Topology, publisher: &Log) -> Result<()> {
        info!(endpoint = %deploy.endpoint, "the topology moved; refreshing the instruction");
        Ok(publisher
            .publish(&Event::from(Deploy {
                topology: Some(topology.clone()),
                ..deploy.clone()
            }))
            .await?)
    }

    /// Polls remote main: the sensor is git, the record is the log.
    ///
    /// A head that differs from what the log records is published as a `Head`,
    /// so a restarted builder learns what main was from the log and never from
    /// a checkout.
    async fn watch(&self, state: &Shared, publisher: &Log) {
        let head = match self.edge.head().await {
            Ok(head) => head,
            Err(e) => {
                warn!(
                    error = &e as &dyn std::error::Error,
                    "the data repo did not answer; the pass runs on the revision the log records"
                );
                return;
            }
        };
        if state.read().expect("the builder's state").head_rev() == Some(&head) {
            return;
        }
        match publisher.publish(&Event::from(Head { rev: head })).await {
            Ok(()) => info!(rev = %head, "main moved"),
            Err(e) => warn!(error = &e as &dyn std::error::Error, "publishing the head"),
        }
    }

    /// Records a revision that does not resolve, once.
    ///
    /// A broken lock heals when the repo does, so nothing here retries.
    async fn refuse(&self, rev: &Rev, error: &Error, publisher: &Log) -> Result<()> {
        let detail = Report::from(error).to_string();
        warn!(
            %rev,
            error = error as &dyn std::error::Error,
            "the revision does not resolve"
        );
        Ok(publisher
            .publish(&Event::from(Refusal { rev: *rev, detail }))
            .await?)
    }

    /// Builds one host's generation into a transcript, records the attempt
    /// against it, then on success makes the bytes reachable and instructs the
    /// host.
    async fn generation(&self, subject: &Subject<'_>, publisher: &Log) -> Result<()> {
        let Subject { resolved, host, .. } = subject;
        let rev = &resolved.rev;
        info!(%host, %rev, "building");
        let (items, backlog) = channel(BACKLOG);
        // The pass's own end of the words: a build that never reached nix has
        // no words but the builder's own, and they belong in the transcript
        // like every other line.
        let refusal = items.clone();
        let (built, transcript) = tokio::join!(
            async move {
                let built = self.edge.build(resolved, host, items).await;
                if let Err(e) = &built {
                    let words = Report::from(e).to_string();
                    for text in words.lines() {
                        refusal
                            .send(proc::Item::Line {
                                stream: proc::Stream::Stderr,
                                text: text.to_owned(),
                            })
                            .await
                            .ok();
                    }
                }
                built
            },
            self.edge.transcript(backlog),
        );
        // The verdict is the build's: a digest with no record is work on every
        // pass and the backoff is keyed on the record, so an attempt that
        // failed to publish would leave this host rebuilding on every pass
        // with nothing pacing it.
        let outcome = if built.is_ok() {
            Outcome::Built
        } else {
            Outcome::Failed
        };
        // The words as one value, addressed by the attempt that produced them.
        // A store that did not take them costs the transcript, never the
        // attempt's record.
        let (pinned, transcript) = match transcript {
            Ok(blob) => {
                let address = Hash::from(*blob.hash.as_bytes());
                (Some(blob), Some(address))
            }
            Err(e) => {
                warn!(%host, error = &e as &dyn std::error::Error, "the store did not take the build's words");
                (None, None)
            }
        };
        self.attempt(subject, outcome, transcript, publisher)
            .await?;
        // The record naming the transcript is on the log, so the pin has
        // nothing left to hold.
        drop(pinned);
        let realised = match built {
            Ok(realised) => realised,
            Err(e) => {
                warn!(%host, error = &e as &dyn std::error::Error, "the build answered with no generation");
                return Ok(());
            }
        };
        info!(%host, system = %realised.path, "built");

        // What a `Build` records is the generation, and a generation whose
        // bytes never reached the object store did not succeed: the chain
        // that puts them there decides the outcome. A failure there is
        // published as one, so the newest record is a failure and the
        // backoff paces the next attempt. `Built` with no `Deploy` behind it
        // then means the process died mid-chain, which is work at once.
        if let Err(e) = self.instruct(subject, realised, publisher).await {
            warn!(%host, error = &e as &dyn std::error::Error, "the generation did not reach the cluster");
            return self
                .attempt(subject, Outcome::Failed, transcript, publisher)
                .await;
        }
        info!(%host, "deployed");
        Ok(())
    }

    /// Makes the generation reachable and tells the host to converge on it.
    ///
    /// The closure's path info and the blobs it names, then the `Deploy` that
    /// names the generation and the hash sequence carrying it. A sealed blob is
    /// inside that closure, so it is ingested, rooted and fetched as one of its
    /// store paths.
    async fn instruct(
        &self,
        subject: &Subject<'_>,
        realised: Realised,
        publisher: &Log,
    ) -> Result<()> {
        let Subject {
            resolved,
            host: _,
            endpoint,
            digest,
            topology,
        } = subject;
        let Realised { path, root } = realised;
        // The closure, pinned by the ingest until the records naming it land:
        // its path infos first, then the `Deploy` that names the hash sequence
        // the whole closure is one object under. Before those records land
        // nothing outlives the process, so an abandoned build leaves no bytes a
        // sweep cannot account for.
        let closure = self.edge.ingest(&path).await?;
        publisher.publish_all(&closure.path_infos).await?;
        // The blobs hold the bytes now; nix may collect its own copy.
        drop(root);

        publisher
            .publish(&Event::from(Deploy {
                endpoint: *endpoint,
                rev: resolved.rev,
                digest: *digest,
                store_path: path,
                // Empty until the app cycle builds components.
                apps: Vec::new(),
                topology: Some((*topology).clone()),
                closure: Hash::from(*closure.blob.as_bytes()),
            }))
            .await?;
        // The record naming the closure is on the log, so every host's mark
        // re-derives it from here on and the pin has nothing left to hold.
        drop(closure);
        Ok(())
    }

    /// Records the attempt: every one gets a record, so a failure is as
    /// visible as a success and out-of-date stays derivable.
    async fn attempt(
        &self,
        subject: &Subject<'_>,
        outcome: Outcome,
        transcript: Option<Hash>,
        publisher: &Log,
    ) -> Result<()> {
        Ok(publisher
            .publish(&Event::from(protocol::Build {
                endpoint: subject.endpoint,
                rev: subject.resolved.rev,
                digest: subject.digest,
                outcome,
                transcript,
            }))
            .await?)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::os::unix::process::ExitStatusExt;
    use std::path::{Path, PathBuf};
    use std::process::ExitStatus;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use belmont_log::fixture::Broker;
    use belmont_log::{At, Log, Position};
    use futures_util::StreamExt;
    use futures_util::future::BoxFuture;
    use lock::{Cluster, Lock};
    use object::{Closure, Policy, Retention, Store};
    use proc::Item;
    use protocol::{Digest, PathInfo, StorePath};
    use tokio::sync::mpsc::{Receiver, Sender};

    use super::*;
    use crate::edge::{Edge, GcRoot, Realised, Resolved, words};
    use crate::state::Shared;

    // The revisions the fixture remote answers with, in the order a test
    // moves main through them.
    const REVS: [&str; 2] = [
        "e4bae1bd10c9c57b2cf517953ab70060a828ee6f",
        "1111111111111111111111111111111111111111",
    ];

    // Returns the revision `REVS[n]` names.
    fn rev(n: usize) -> Rev {
        REVS[n].parse().expect("a revision")
    }

    // How a scripted build ends.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Ending {
        // nix built it.
        Built,
        // nix ran and said no.
        Failed,
        // nix never started, so the only words are the builder's own.
        Unstarted,
    }

    // A scripted edge: the lock crate's committed data repo as every
    // revision's tree, and builds that end as the test set them, with no
    // network, no nix and no store paths.
    //
    // Cloning shares the script, so the test reads what the loop did while
    // the loop is still running.
    #[derive(Clone, Debug)]
    struct Fake(std::sync::Arc<Script>);

    #[derive(Debug)]
    struct Script {
        head: Mutex<Rev>,
        // Whether the revision's tree is fetched at all.
        fetches: Mutex<bool>,
        // Whether the fetched revision resolves to a verified cluster.
        resolves: Mutex<bool>,
        // The data repo a revision resolves from. The lock crate's committed
        // fixture until a test hands over one of its own.
        repo: Mutex<PathBuf>,
        // Whether the store takes a built closure.
        ingests: Mutex<bool>,
        // The store a scripted ingest writes into: the builder's own, handed
        // over by `service` once it is open.
        store: std::sync::OnceLock<Store>,
        // Every transcript the store took, in the order the passes ingested
        // them: the bytes the record's address is of.
        transcripts: Mutex<Vec<Vec<u8>>>,
        // How each host's build ends; a host the test says nothing about
        // builds.
        endings: Mutex<BTreeMap<String, Ending>>,
        // Every host built, in order.
        built: Mutex<Vec<String>>,
    }

    impl Fake {
        // Returns a script that fetches, resolves, ingests, and builds.
        fn new() -> Self {
            Fake(std::sync::Arc::new(Script {
                head: Mutex::new(REVS[0].parse().unwrap()),
                fetches: Mutex::new(true),
                resolves: Mutex::new(true),
                repo: Mutex::new(fixture()),
                ingests: Mutex::new(true),
                store: std::sync::OnceLock::new(),
                transcripts: Mutex::new(Vec::new()),
                endings: Mutex::new(BTreeMap::new()),
                built: Mutex::new(Vec::new()),
            }))
        }

        // Returns every host built, in order.
        fn built(&self) -> Vec<String> {
            self.0.built.lock().expect("the built hosts").clone()
        }

        // Returns every transcript the store took, in ingest order.
        fn transcripts(&self) -> Vec<Vec<u8>> {
            self.0.transcripts.lock().expect("the transcripts").clone()
        }

        // Returns how `host`'s build ends.
        fn ending(&self, host: &Name) -> Ending {
            *self
                .0
                .endings
                .lock()
                .expect("the endings")
                .get(host.as_str())
                .unwrap_or(&Ending::Built)
        }

        // Moves the revision the remote answers with.
        fn moves(&self, rev: &str) {
            *self.0.head.lock().expect("the head") = rev.parse().expect("a revision");
        }

        // Sets whether the revision's tree is fetched.
        fn fetches(&self, fetches: bool) {
            *self.0.fetches.lock().expect("the fetch") = fetches;
        }

        // Sets whether the revision resolves.
        fn resolves(&self, resolves: bool) {
            *self.0.resolves.lock().expect("the resolution") = resolves;
        }

        // Moves the data repo a revision resolves from, which is how a test
        // moves the declaration under the cluster.
        fn declares(&self, repo: PathBuf) {
            *self.0.repo.lock().expect("the data repo") = repo;
        }

        // Hands the scripted edge the store its ingest writes into.
        fn holds(&self, store: Store) {
            self.0.store.set(store).ok();
        }

        // Sets whether the store takes a built closure.
        fn ingests(&self, ingests: bool) {
            *self.0.ingests.lock().expect("the ingest") = ingests;
        }

        // Sets how `host`'s build ends.
        fn ends(&self, host: &str, ending: Ending) {
            self.0
                .endings
                .lock()
                .expect("the endings")
                .insert(host.into(), ending);
        }
    }

    impl Edge for Fake {
        fn head(&self) -> BoxFuture<'_, Result<Rev>> {
            Box::pin(async move { Ok(*self.0.head.lock().expect("the head")) })
        }

        fn resolve<'a>(&'a self, rev: &'a Rev) -> BoxFuture<'a, Result<Resolved>> {
            Box::pin(async move {
                if !*self.0.fetches.lock().expect("the fetch") {
                    return Err(Error::Fetch("the remote did not answer".into()));
                }
                if !*self.0.resolves.lock().expect("the resolution") {
                    return Err(Error::Declaration(
                        format!("the lock at {rev} does not verify").into(),
                    ));
                }
                let cluster = cluster(&self.0.repo.lock().expect("the data repo"));
                let lock = cluster
                    .lock()
                    .map_err(|e| Error::Declaration(Box::new(e)))?;
                Ok(Resolved {
                    rev: *rev,
                    cluster,
                    lock,
                })
            })
        }

        fn build<'a>(
            &'a self,
            _at: &'a Resolved,
            host: &'a Name,
            items: Sender<Item>,
        ) -> BoxFuture<'a, Result<Realised>> {
            Box::pin(async move {
                self.0
                    .built
                    .lock()
                    .expect("the built hosts")
                    .push(host.to_string());
                let line = |stream, text: &str| Item::Line {
                    stream,
                    text: text.to_owned(),
                };
                match self.ending(host) {
                    Ending::Built => {
                        items
                            .send(line(proc::Stream::Stdout, "building"))
                            .await
                            .ok();
                        items.send(Item::Exit(ExitStatus::from_raw(0))).await.ok();
                        Ok(Realised {
                            path: toplevel(host),
                            root: GcRoot::default(),
                        })
                    }
                    Ending::Failed => {
                        items
                            .send(line(proc::Stream::Stderr, "error: builder for host failed"))
                            .await
                            .ok();
                        items
                            .send(Item::Exit(ExitStatus::from_raw(1 << 8)))
                            .await
                            .ok();
                        Err(
                            build::Error::Realised("`nix build` exited with exit status: 1".into())
                                .into(),
                        )
                    }
                    Ending::Unstarted => {
                        Err(build::Error::Declared("embedded: not implemented".into()).into())
                    }
                }
            })
        }

        fn transcript(&self, backlog: Receiver<Item>) -> BoxFuture<'_, Result<object::Blob>> {
            Box::pin(async move {
                // The stream the real edge builds, teed into the script: the
                // bytes the store hashed are the bytes a test reads back.
                let taken = std::sync::Arc::new(Mutex::new(Vec::new()));
                let seen = taken.clone();
                let words = words(backlog).inspect(move |chunk| {
                    if let Ok(chunk) = chunk {
                        seen.lock()
                            .expect("the transcript")
                            .extend_from_slice(chunk);
                    }
                });
                let store = self.0.store.get().expect("the builder's store");
                let blob = store.add_stream(words).await?;
                let taken = std::mem::take(&mut *taken.lock().expect("the transcript"));
                self.0
                    .transcripts
                    .lock()
                    .expect("the transcripts")
                    .push(taken);
                Ok(blob)
            })
        }

        fn ingest<'a>(&'a self, toplevel: &'a StorePath) -> BoxFuture<'a, Result<Closure>> {
            Box::pin(async move {
                if !*self.0.ingests.lock().expect("the ingest") {
                    return Err(object::Error::Record(format!(
                        "the store did not take {toplevel}"
                    ))
                    .into());
                }
                // A scripted nar: one path info per toplevel, and the hash
                // sequence over it pinned in the store, exactly as the real
                // ingest leaves a closure.
                let store = self.0.store.get().expect("the builder's store");
                let path_infos = vec![PathInfo {
                    store_path: toplevel.clone(),
                    nar_hash: "sha256-x".into(),
                    nar_size: 1,
                    references: Vec::new(),
                    signatures: Vec::new(),
                    ca: None,
                    blob: Hash::new(toplevel.to_string().as_bytes()),
                }];
                Ok(store.closure(path_infos).await?)
            })
        }

        // A scripted edge links nothing, so there is nothing to release.
        fn release(&self, _lock: &Lock) -> Result<()> {
            Ok(())
        }
    }

    // Returns the toplevel a scripted build answers with: a store path whose
    // digest is the host's own name, so one host's records are another's
    // neighbours.
    fn toplevel(host: &Name) -> StorePath {
        let mut digest = [0u8; Digest::LEN];
        for (slot, byte) in digest.iter_mut().zip(host.as_str().bytes()) {
            *slot = byte;
        }
        format!("/nix/store/{}-{host}", Digest::from(digest))
            .parse()
            .expect("a store path")
    }

    // Returns the lock crate's committed data repo, read as the workspace's
    // authored ground truth.
    //
    // Nothing here writes to it.
    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../crates/lock/tests/fixture")
    }

    // Returns the `dev` cluster of the data repo at `repo`.
    fn cluster(repo: &Path) -> Cluster {
        Cluster::open(&repo.join("clusters/dev")).expect("the cluster opens")
    }

    // Returns the committed lock, through the one verification.
    fn locked() -> Lock {
        cluster(&fixture())
            .lock()
            .expect("the fixture lock verifies")
    }

    // Returns `name` as a host name.
    fn host(name: &str) -> Name {
        name.parse().expect("a host name")
    }

    // Returns the endpoint id derived from the one-byte key `n`: a card no
    // committed declaration holds.
    fn endpoint(n: u8) -> EndpointId {
        identity::SecretKey::from_bytes(&[n; 32]).public()
    }

    // Returns one host's digest and endpoint, as the fixture lock derives
    // them.
    fn declared(lock: &Lock, name: &str) -> (Hash, EndpointId) {
        let host = host(name);
        (
            lock.digest(&host).expect("the digest"),
            lock.hosts()[name].identity,
        )
    }

    // Returns a handle on `broker`.
    async fn scratch(broker: &Broker) -> Log {
        Log::open(broker.at()).await.expect("the scratch broker")
    }

    // A builder's way to the log: a fresh connection per ask, exactly the
    // production shape.
    #[derive(Debug)]
    struct Scratch(std::net::SocketAddr);

    impl belmont_log::Dial for Scratch {
        fn dial(&self) -> BoxFuture<'_, Result<Log, Box<dyn std::error::Error + Send + Sync>>> {
            let addr = self.0;
            Box::pin(
                async move { Ok(Log::open(At::Local(addr.to_string(), Broker::account())).await?) },
            )
        }
    }

    // Returns a builder over a scratch store, with `edge` in nix's place.
    async fn service(broker: &Broker, dir: &Path, edge: Fake) -> Builder {
        let dial = std::sync::Arc::new(Scratch(broker.addr));
        let store = Store::open(dir, Policy::new(dial.clone(), Retention::Rooted))
            .await
            .expect("the blob store");
        edge.holds(store);
        Builder::with(std::sync::Arc::new(edge), dial)
    }

    // The events the log carries, split by message type: the one place the sum
    // is spelled out.
    #[derive(Default)]
    struct Seen {
        heads: Vec<Head>,
        builds: Vec<protocol::Build>,
        deploys: Vec<Deploy>,
        refusals: Vec<Refusal>,
    }

    impl Seen {
        // Returns what the event topic holds right now, by message type.
        async fn new(log: &Log) -> Self {
            let mut seen = Seen::default();
            for record in log.replay::<Event>().await.expect("the event topic") {
                match record.payload {
                    Event::Head(head) => seen.heads.push(head),
                    Event::Build(build) => seen.builds.push(build),
                    Event::Deploy(deploy) => seen.deploys.push(deploy),
                    Event::Refusal(refusal) => seen.refusals.push(refusal),
                    Event::Status(_) => {}
                }
            }
            seen
        }

        // Returns every recorded outcome, in log order.
        fn outcomes(&self) -> Vec<Outcome> {
            self.builds.iter().map(|build| build.outcome).collect()
        }
    }

    // Returns the fold `Builder::follow` runs, as a task of its own, with the
    // position and the publisher a pass takes. The tests that drive passes one
    // at a time compose exactly what the loop does.
    async fn folding(broker: &Broker) -> (Shared, Position, Log) {
        let state = Shared::default();
        let fold = crate::state::reduce(state.clone());
        let at = fold.position();
        let log = scratch(broker).await;
        tokio::spawn(async move { fold.follow(&log, crate::CONSUMER).await });
        at.replayed().await.expect("the fold's replay");
        (state, at, scratch(broker).await)
    }

    // Runs one pass and waits for this builder's fold to read what it
    // published, which is `ready`.
    //
    // Every level a pass acts on is read from the fold, so the pass that
    // publishes a level and the pass that acts on it are two: the loop is
    // woken by the fold's own read, and a test driving passes one at a time
    // steps the fold between them.
    async fn passed(
        builder: &Builder,
        state: &Shared,
        at: &mut Position,
        publisher: &Log,
        ready: impl Fn(&crate::state::State) -> bool,
    ) {
        builder.pass(state, publisher).await.unwrap();
        while !ready(&state.read().expect("the builder's state")) {
            at.changed().await.expect("the fold beside the pass");
        }
    }

    // Runs the loop until `ready` holds over the records the log carries, and
    // returns them.
    //
    // The follow runs forever, so the read races it.
    async fn until(
        builder: &Builder,
        broker: &Broker,
        what: &str,
        ready: impl Fn(&Seen) -> bool,
    ) -> Seen {
        let log = scratch(broker).await;
        let publisher = scratch(broker).await;
        let reader = scratch(broker).await;
        tokio::select! {
            result = builder.follow(&log, publisher) => panic!("the follow ended: {result:?}"),
            seen = async {
                let deadline = Instant::now() + Duration::from_secs(30);
                loop {
                    let seen = Seen::new(&reader).await;
                    if ready(&seen) {
                        return seen;
                    }
                    assert!(Instant::now() < deadline, "{what}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            } => seen,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn moving_head_is_published_as_a_head_event() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        let builder = service(&broker, dir.path(), edge.clone()).await;
        let (state, _at, publisher) = folding(&broker).await;
        let reader = scratch(&broker).await;

        builder.pass(&state, &publisher).await.unwrap();
        assert_eq!(Seen::new(&reader).await.heads[0].rev, rev(0));

        edge.moves(REVS[1]);
        builder.pass(&state, &publisher).await.unwrap();
        assert_eq!(
            Seen::new(&reader)
                .await
                .heads
                .iter()
                .map(|head| head.rev)
                .collect::<Vec<_>>(),
            [rev(0), rev(1)]
        );
    }

    // Every decision a pass takes is read from the fold, so the fold is the
    // whole of what stops a pass acting on a level twice: publishing the head
    // again, or rebuilding a host it has already instructed. Once this
    // builder's fold holds the records the first pass wrote, no pass beside it
    // does any of that again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_publisher_does_not_act_twice_on_the_write_its_fold_read_back() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        let builder = service(&broker, dir.path(), edge.clone()).await;
        let (state, mut at, publisher) = folding(&broker).await;

        let lock = locked();
        let hosts: Vec<(Hash, EndpointId)> = ["dev-3", "local-server"]
            .iter()
            .map(|name| declared(&lock, name))
            .collect();
        // The head, then the generations the pass acting on it builds.
        passed(&builder, &state, &mut at, &publisher, |state| {
            state.head_rev() == Some(&rev(0))
        })
        .await;
        passed(&builder, &state, &mut at, &publisher, |state| {
            hosts.iter().all(|(digest, endpoint)| {
                state.instructed(endpoint).map(|deploy| deploy.digest) == Some(*digest)
            })
        })
        .await;

        for _ in 0..2 {
            builder.pass(&state, &publisher).await.unwrap();
        }

        let seen = Seen::new(&scratch(&broker).await).await;
        assert_eq!(seen.heads.len(), 1);
        assert_eq!(seen.outcomes(), [Outcome::Built, Outcome::Built]);
        assert_eq!(seen.deploys.len(), 2);
        assert_eq!(edge.built(), ["dev-3", "local-server"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn out_of_date_host_is_built_and_instructed() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        let builder = service(&broker, dir.path(), edge.clone()).await;
        let seen = until(&builder, &broker, "both hosts deployed", |seen| {
            seen.deploys.len() == 2
        })
        .await;

        let lock = locked();
        assert_eq!(edge.built(), ["dev-3", "local-server"]);
        assert_eq!(seen.outcomes(), [Outcome::Built, Outcome::Built]);

        let (digest, endpoint) = declared(&lock, "dev-3");
        let deploy = seen
            .deploys
            .iter()
            .find(|deploy| deploy.endpoint == endpoint)
            .expect("dev-3's instruction");
        assert_eq!(deploy.digest, digest);
        assert_eq!(deploy.rev, rev(0));
        assert_eq!(deploy.store_path, toplevel(&host("dev-3")));
        assert!(deploy.apps.is_empty());
        let topology = deploy.topology.as_ref().expect("the topology");
        assert_eq!(topology.log.len(), 1);
        assert_eq!(topology.object.len(), 1);

        // One PathInfo per store path of each closure.
        let path_infos = scratch(&broker).await;
        let published = path_infos.replay::<PathInfo>().await.unwrap();
        assert_eq!(published.len(), 2);
    }

    // Returns the fixture data repo copied into `dir`, with `cluster.toml`
    // rewritten by `edit` and its lock re-authored over the committed cards
    // plus `cards`.
    //
    // The declaration is what a revision is, so a test that moves the
    // declaration writes one: the lock the builder then resolves is authored
    // and verified through the crate's own public surface, exactly as the
    // operator's would be.
    fn declaring(
        dir: &Path,
        cards: &[(&str, EndpointId)],
        edit: impl FnOnce(&str) -> String,
    ) -> PathBuf {
        let repo = dir.join("infra");
        for entry in walkdir::WalkDir::new(fixture()) {
            let entry = entry.expect("the fixture reads");
            let to = repo.join(
                entry
                    .path()
                    .strip_prefix(fixture())
                    .expect("under the fixture"),
            );
            if entry.file_type().is_dir() {
                std::fs::create_dir_all(&to).expect("the directory");
            } else {
                std::fs::copy(entry.path(), &to).expect("the file");
            }
        }
        let manifest = repo.join("clusters/dev/cluster.toml");
        let declared = edit(&std::fs::read_to_string(&manifest).expect("the manifest"));
        std::fs::write(&manifest, declared).expect("the manifest");

        let cluster = cluster(&repo);
        let mut resolutions = locked().to_resolutions();
        for (name, card) in cards {
            resolutions.hosts.insert(host(name), *card);
        }
        let lock = Lock::build(&cluster, resolutions).expect("the declaration authors");
        std::fs::write(cluster.lock_path(), lock.render().expect("the rendering"))
            .expect("the lock");
        repo
    }

    // The member list is the one part of a declaration that reaches no host's
    // build digest, so removing a host moves nothing a rebuild would carry.
    // The instruction carries it instead: the fold holds each host's whole
    // `Deploy`, and a host done on the digest and stale on the topology is
    // refreshed by republishing that instruction with the current one. What
    // reaches the remaining hosts is a member set the removed host is not in,
    // which is what their endpoints refuse it on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_removed_from_the_declaration_is_republished_out_of_the_membership() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let leaving = endpoint(9);
        // A third host, running no service and on an architecture the cluster
        // already names, so its arrival and departure move nothing but the
        // member list.
        let three = declaring(scratch.path(), &[("dev-4", leaving)], |manifest| {
            format!(
                "{manifest}\ndev-4 = {{ location = \"metal\", architecture = \"aarch64\", \
                 features = [\"base\"] }}\n"
            )
        });

        let edge = Fake::new();
        edge.declares(three);
        let builder = service(&broker, dir.path(), edge.clone()).await;
        let seen = until(&builder, &broker, "three hosts deployed", |seen| {
            seen.deploys.len() == 3
        })
        .await;
        assert_eq!(edge.built(), ["dev-3", "dev-4", "local-server"]);
        for deploy in &seen.deploys {
            let topology = deploy.topology.as_ref().expect("the topology");
            assert_eq!(topology.member.len(), 3, "{:?}", topology.member);
            assert!(topology.member.contains(&leaving));
        }

        // The declaration loses the host, at a revision of its own. No
        // remaining host's digest moves, so nothing is built.
        edge.declares(fixture());
        edge.moves(REVS[1]);
        let staying = ["dev-3", "local-server"].map(|name| declared(&locked(), name).1);
        let seen = until(&builder, &broker, "the smaller member set", |seen| {
            let newest = newest(seen);
            staying.iter().all(|endpoint| {
                newest[endpoint]
                    .topology
                    .as_ref()
                    .is_some_and(|topology| topology.member.len() == 2)
            })
        })
        .await;
        assert_eq!(edge.built(), ["dev-3", "dev-4", "local-server"]);

        let newest = newest(&seen);
        let lock = locked();
        for name in ["dev-3", "local-server"] {
            let (digest, endpoint) = declared(&lock, name);
            let deploy = &newest[&endpoint];
            // The generation is the one the host is already running: the
            // refresh is one record and no rebuild.
            assert_eq!(deploy.digest, digest);
            assert_eq!(deploy.store_path, toplevel(&host(name)));
            let topology = deploy.topology.as_ref().expect("the topology");
            assert_eq!(topology.member.len(), 2);
            assert!(!topology.member.contains(&leaving));
        }
        // The removed host is instructed nothing further: its own newest
        // instruction is the one it was already running.
        assert_eq!(newest[&leaving].topology.as_ref().unwrap().member.len(), 3);
    }

    // Returns each host's newest instruction, which is what its own fold reads
    // the log down to.
    fn newest(seen: &Seen) -> BTreeMap<EndpointId, Deploy> {
        seen.deploys
            .iter()
            .map(|deploy| (deploy.endpoint, deploy.clone()))
            .collect()
    }

    // A restarted builder derives this from the log alone.
    #[tokio::test(flavor = "multi_thread")]
    async fn instructed_digest_is_not_built_again() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        let builder = service(&broker, dir.path(), edge.clone()).await;
        until(&builder, &broker, "both hosts deployed", |seen| {
            seen.deploys.len() == 2
        })
        .await;
        assert_eq!(edge.built().len(), 2);

        // A second builder over the same log: the fold is its whole state.
        let restarted = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        let restarted = service(&broker, restarted.path(), edge.clone()).await;
        until(&restarted, &broker, "the restart's pass", |seen| {
            !seen.heads.is_empty() && seen.deploys.len() == 2
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(edge.built().is_empty(), "{:?}", edge.built());
    }

    // A crash between the build and the instruction would otherwise strand the
    // host forever.
    #[tokio::test(flavor = "multi_thread")]
    async fn built_digest_with_no_instruction_is_built_again() {
        let broker = Broker::start();
        let lock = locked();
        let publisher = scratch(&broker).await;
        for name in ["dev-3", "local-server"] {
            let (digest, endpoint) = declared(&lock, name);
            publisher
                .publish_all([&Event::from(protocol::Build {
                    endpoint,
                    rev: rev(0),
                    digest,
                    outcome: Outcome::Built,
                    transcript: None,
                })])
                .await
                .unwrap();
        }

        let dir = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        let builder = service(&broker, dir.path(), edge.clone()).await;
        until(&builder, &broker, "both hosts deployed", |seen| {
            seen.deploys.len() == 2
        })
        .await;
        assert_eq!(edge.built(), ["dev-3", "local-server"]);
    }

    // The retry is measured from the failure record's own publication time, and
    // the batches other records drive cannot bring it forward.
    #[tokio::test(flavor = "multi_thread")]
    async fn failed_digest_is_not_retried_before_its_wait() {
        let broker = Broker::start();
        let lock = locked();
        let publisher = scratch(&broker).await;
        for name in ["dev-3", "local-server"] {
            let (digest, endpoint) = declared(&lock, name);
            publisher
                .publish_all([&Event::from(protocol::Build {
                    endpoint,
                    rev: rev(0),
                    digest,
                    outcome: Outcome::Failed,
                    transcript: None,
                })])
                .await
                .unwrap();
        }

        let dir = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        let builder = service(&broker, dir.path(), edge.clone()).await;
        until(&builder, &broker, "the head", |seen| !seen.heads.is_empty()).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(edge.built().is_empty(), "{:?}", edge.built());
    }

    // The generation is the bytes, so a closure that never reached the store
    // did not succeed. The record is a failure, the backoff holds the next
    // attempt, and one persistently broken ingest costs one attempt per host
    // rather than a rebuild per pass.
    #[tokio::test(flavor = "multi_thread")]
    async fn failing_post_build_step_is_paced_by_its_own_record() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::new();
        fake.ingests(false);
        let builder = service(&broker, dir.path(), fake.clone()).await;
        let seen = until(&builder, &broker, "both failures", |seen| {
            seen.outcomes()
                .iter()
                .filter(|outcome| **outcome == Outcome::Failed)
                .count()
                == 2
        })
        .await;
        assert!(seen.deploys.is_empty());

        // The wait the record carries is minutes: nothing attempts again
        // inside it, whatever batches the builder's own records drive.
        tokio::time::sleep(Duration::from_secs(2)).await;
        let seen = Seen::new(&scratch(&broker).await).await;
        assert_eq!(
            fake.built(),
            ["dev-3", "local-server"],
            "{:?}",
            fake.built()
        );
        assert_eq!(
            seen.outcomes(),
            [
                Outcome::Built,
                Outcome::Failed,
                Outcome::Built,
                Outcome::Failed
            ]
        );
    }

    // The refusal heals when the repo moves, not before.
    #[tokio::test(flavor = "multi_thread")]
    async fn revision_that_does_not_resolve_is_refused_once() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        edge.resolves(false);
        let builder = service(&broker, dir.path(), edge.clone()).await;
        let (state, mut at, publisher) = folding(&broker).await;
        let reader = scratch(&broker).await;

        passed(&builder, &state, &mut at, &publisher, |state| {
            state.head_rev() == Some(&rev(0))
        })
        .await;
        passed(&builder, &state, &mut at, &publisher, |state| {
            state.refused(&rev(0))
        })
        .await;
        for _ in 0..2 {
            builder.pass(&state, &publisher).await.unwrap();
        }
        let seen = Seen::new(&reader).await;
        assert_eq!(seen.refusals.len(), 1);
        assert_eq!(seen.refusals[0].rev, rev(0));
        assert!(seen.refusals[0].detail.contains("does not verify"));
        assert!(seen.builds.is_empty());
        assert!(edge.built().is_empty());

        // The repo moves: the new revision is resolved on its own terms.
        edge.resolves(true);
        edge.moves(REVS[1]);
        passed(&builder, &state, &mut at, &publisher, |state| {
            state.head_rev() == Some(&rev(1))
        })
        .await;
        builder.pass(&state, &publisher).await.unwrap();
        let seen = Seen::new(&reader).await;
        assert_eq!(seen.deploys.len(), 2);
        assert!(seen.deploys.iter().all(|deploy| deploy.rev == rev(1)));
    }

    // A refusal is permanent until the repo moves, so pacing a blip in the
    // network, in nix or in a store write as one would strand that revision
    // until somebody pushed a new commit.
    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_that_fails_is_retried_at_the_same_revision() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        edge.fetches(false);
        let builder = service(&broker, dir.path(), edge.clone()).await;
        let (state, mut at, publisher) = folding(&broker).await;
        let reader = scratch(&broker).await;

        passed(&builder, &state, &mut at, &publisher, |state| {
            state.head_rev() == Some(&rev(0))
        })
        .await;
        for _ in 0..2 {
            builder.pass(&state, &publisher).await.unwrap();
        }
        let seen = Seen::new(&reader).await;
        assert_eq!(seen.heads.len(), 1);
        assert_eq!(seen.heads[0].rev, rev(0));
        assert!(seen.refusals.is_empty(), "{:?}", seen.refusals);
        assert!(seen.builds.is_empty());
        assert!(edge.built().is_empty(), "{:?}", edge.built());

        // The fetch answers again. Main has not moved, so the revision it is
        // still sitting on is the one that builds.
        edge.fetches(true);
        builder.pass(&state, &publisher).await.unwrap();
        let seen = Seen::new(&reader).await;
        assert_eq!(seen.deploys.len(), 2);
        assert!(seen.deploys.iter().all(|deploy| deploy.rev == rev(0)));
        assert!(seen.refusals.is_empty(), "{:?}", seen.refusals);
    }

    // The failure set is keyed by log offset, so one failure counted twice
    // doubles the wait before the next attempt. The count is a record's, not a
    // pass's: with another writer on the topic, the position a publish answers
    // with is frequently another record's, and a pass that folded its own
    // record there counts its failure at two offsets. The state a pass leaves
    // is the state its own log replays to.
    #[tokio::test(flavor = "multi_thread")]
    async fn one_failure_is_counted_once() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        for name in ["dev-3", "local-server"] {
            edge.ends(name, Ending::Failed);
        }
        let builder = service(&broker, dir.path(), edge).await;

        // The topic, created once: writers racing its creation read it back
        // mid-creation.
        let seeded = scratch(&broker).await;
        seeded.publish_all([&noise(9)]).await.unwrap();

        // Other writers on the event topic, as every host of a cluster is.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut writers = Vec::new();
        for n in 0..4u8 {
            let writer = scratch(&broker).await;
            let stop = stop.clone();
            writers.push(tokio::spawn(async move {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    writer.publish_all([&noise(n)]).await.expect("the writer");
                }
            }));
        }

        let (state, mut at, publisher) = folding(&broker).await;
        let lock = locked();
        let digests: Vec<Hash> = ["dev-3", "local-server"]
            .iter()
            .map(|name| declared(&lock, name).0)
            .collect();
        // The head, then the attempts the pass acting on it records.
        passed(&builder, &state, &mut at, &publisher, |state| {
            state.head_rev() == Some(&rev(0))
        })
        .await;
        passed(&builder, &state, &mut at, &publisher, |state| {
            digests.iter().all(|digest| !state.due(digest))
        })
        .await;

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for writer in writers {
            writer.await.unwrap();
        }

        let replayed = crate::state::reduce(Shared::default())
            .replay(&scratch(&broker).await)
            .await
            .unwrap();
        assert_eq!(
            *state.read().expect("the builder's state"),
            *replayed.read().expect("the replayed state")
        );
    }

    // Returns a Status from the host `n` names: a record this builder folds to
    // nothing, and another writer's position on its topic.
    fn noise(n: u8) -> Event {
        protocol::Status {
            endpoint: identity::SecretKey::from_bytes(&[n; 32]).public(),
            digest: Hash::from([n; 32]),
            outcome: protocol::status::Outcome::Switched,
            detail: String::new(),
        }
        .into()
    }

    // A transcript is a value: the words are complete before the attempt's
    // record exists, because the address the record names cannot be known
    // otherwise. Every attempt records one, whatever the build came to, and
    // the address is of exactly the bytes the store took.
    #[tokio::test(flavor = "multi_thread")]
    async fn every_attempt_records_a_transcript_of_its_words() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        edge.ends("dev-3", Ending::Failed);
        edge.ends("local-server", Ending::Unstarted);
        let builder = service(&broker, dir.path(), edge.clone()).await;
        let (state, mut at, publisher) = folding(&broker).await;
        passed(&builder, &state, &mut at, &publisher, |state| {
            state.head_rev() == Some(&rev(0))
        })
        .await;
        builder.pass(&state, &publisher).await.unwrap();
        let seen = Seen::new(&scratch(&broker).await).await;
        assert_eq!(seen.outcomes(), [Outcome::Failed, Outcome::Failed]);
        assert!(seen.deploys.is_empty());

        // nix said no, and nix never ran: each attempt's own words, the
        // builder's own refusal among them.
        let taken = edge.transcripts();
        assert_eq!(taken.len(), 2);
        for (words, expected) in taken.iter().zip(["error: builder", "embedded"]) {
            let words = String::from_utf8(words.clone()).expect("a transcript");
            assert!(words.contains(expected), "{words:?}");
            assert!(words.ends_with('\n'), "{words:?}");
        }

        // The record names the address of exactly those bytes.
        let recorded: HashSet<Option<Hash>> =
            seen.builds.iter().map(|build| build.transcript).collect();
        let ingested: HashSet<Option<Hash>> =
            taken.iter().map(|words| Some(Hash::new(words))).collect();
        assert_eq!(recorded, ingested);
    }
}
