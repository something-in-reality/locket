//! One pass: watch main, resolve the revision the log records, derive which
//! of the cluster's hosts are out of date, and build them. Level-triggered
//! and stateless: a pass acts on the fold and on its own reading of the
//! remote, never on what a previous pass remembered, so a torn-down round
//! re-derives rather than resuming.

use belmont_log::{Log, Published, Record, Trigger};
use identity::{EndpointId, Name};
use lock::{Hash, Rev};
use object::ingest::Pins;
use protocol::{
    Deploy, End, Event, Head, Line, Output, Refusal, Report, Secret, Stream, Topology,
    build::Outcome, output,
};
use tokio::sync::mpsc::{Receiver, channel};
use tracing::{info, warn};

use crate::edge::{Realised, Resolved};
use crate::error::{Error, Result};
use crate::state::State;
use crate::{BACKLOG, Builder};

/// The host one pass is building: the revision it resolved, the host itself,
/// and what the two derive: the endpoint every record about it names, and the
/// digest of its build input.
struct Subject<'a> {
    /// The revision this pass resolved, and the declaration it holds.
    at: &'a Resolved,
    /// The host being built.
    host: &'a Name,
    /// Its endpoint, from the card the lock carries.
    endpoint: EndpointId,
    /// The digest of what it builds from.
    digest: Hash,
}

impl Builder {
    /// Runs one pass over the cluster's declaration.
    pub(crate) async fn pass(
        &self,
        state: &mut State,
        trigger: Trigger,
        publisher: &Log,
    ) -> Result<()> {
        let now = Published::now()?;
        self.watch(state, publisher).await;

        let Some(rev) = state.head_rev().copied() else {
            return Ok(());
        };
        // A refused revision heals when the repo does: the fold knows the
        // refusal is already published, and nothing retries until main moves.
        if state.refused(&rev) {
            return Ok(());
        }
        let at = match self.edge.resolve(&rev).await {
            Ok(at) => at,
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
            Err(e) => return self.refuse(state, &rev, &e, publisher).await,
        };
        // The roots of hosts this revision no longer declares, released. A
        // roots directory that cannot be read costs a release, never a pass.
        if let Err(e) = self.edge.release(&at.lock) {
            warn!(
                error = &e as &dyn std::error::Error,
                "releasing the build roots"
            );
        }

        for (host, declared) in at.lock.hosts() {
            let digest = match at.lock.digest(host) {
                Ok(digest) => digest,
                Err(e) => {
                    warn!(%host, error = &e as &dyn std::error::Error, "the host has no build input");
                    continue;
                }
            };
            let subject = Subject {
                at: &at,
                host,
                endpoint: declared.identity,
                digest,
            };
            if state.instructed(&subject.endpoint, &digest) || !state.due(&digest, trigger, now) {
                continue;
            }
            // One host's failure is one host's: the record is on the log, the
            // retry is derived from it, and the cluster is never frozen by one
            // broken subject.
            if let Err(e) = self.generation(state, &subject, publisher).await {
                warn!(%host, error = &e as &dyn std::error::Error, "the host did not deploy");
            }
        }
        Ok(())
    }

    /// Polls remote main: the sensor is git, the record is the log.
    ///
    /// A head that differs from what the log records is published as a `Head`,
    /// so a restarted builder learns what main was from the log and never from
    /// a checkout.
    async fn watch(&self, state: &mut State, publisher: &Log) {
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
        if state.head_rev() == Some(&head) {
            return;
        }
        let event = Event::from(Head {
            rev: head.to_string(),
        });
        let at = match publisher.publish(&event).await {
            Ok(at) => at,
            Err(e) => {
                warn!(error = &e as &dyn std::error::Error, "publishing the head");
                return;
            }
        };
        info!(rev = %head, "main moved");
        state.fold(Record::from_parts(at, event));
    }

    /// Records a revision that does not resolve, once.
    ///
    /// A broken lock heals when the repo does, so nothing here retries.
    async fn refuse(
        &self,
        state: &mut State,
        rev: &Rev,
        error: &Error,
        publisher: &Log,
    ) -> Result<()> {
        let detail = Report::from(error).to_string();
        warn!(
            %rev,
            error = error as &dyn std::error::Error,
            "the revision does not resolve"
        );
        let event = Event::from(Refusal {
            rev: rev.to_string(),
            detail,
        });
        let at = publisher.publish(&event).await?;
        state.fold(Record::from_parts(at, event));
        Ok(())
    }

    /// Builds one host's generation with its words on the log, records the
    /// attempt, then on success makes the bytes reachable and instructs the
    /// host.
    async fn generation(
        &self,
        state: &mut State,
        subject: &Subject<'_>,
        publisher: &Log,
    ) -> Result<()> {
        let Subject {
            at, host, digest, ..
        } = subject;
        let rev = &at.rev;
        info!(%host, %rev, "building");
        let (items, backlog) = channel(BACKLOG);
        let (built, ()) = tokio::join!(
            self.edge.build(at, host, items),
            words(publisher, digest, backlog)
        );
        // The builder's own refusal words, on the stream the digest keys: a
        // build that never reached nix has no other words at all.
        if let Err(e) = &built {
            let words = Report::from(e).to_string();
            for text in words.lines() {
                line(publisher, digest, Stream::Stderr, text).await;
            }
        }
        // The verdict is the build's, and it is recorded before the stream is
        // closed: a digest with no record is work on every trigger and the
        // backoff is keyed on the record, so a terminator that failed to
        // publish would leave this host rebuilding on every trigger with
        // nothing pacing it.
        let outcome = if built.is_ok() {
            Outcome::Built
        } else {
            Outcome::Failed
        };
        self.attempt(state, subject, outcome, publisher).await?;
        // The stream is closed however the attempt ended: nix exited, nix
        // failed, or nix never ran. The batch verb, as every append to this
        // topic is: nothing reads an output record's position, and the one a
        // publish answers with costs an exchange of its own.
        publisher
            .publish_all([&Output {
                digest: digest.as_bytes().to_vec(),
                kind: Some(output::Kind::End(End {})),
            }])
            .await?;
        let realised = match built {
            Ok(realised) => realised,
            Err(e) => {
                warn!(%host, error = &e as &dyn std::error::Error, "the build answered with no generation");
                return Ok(());
            }
        };
        info!(%host, system = %realised.path.display(), "built");

        // What a `Build` records is the generation, and a generation whose
        // bytes never reached the object store did not succeed: the chain
        // that puts them there decides the outcome. A failure there is
        // published as one, so the newest record is a failure and the
        // backoff paces the next attempt. `Built` with no `Deploy` behind it
        // then means the process died mid-chain, which is work at once.
        if let Err(e) = self.instruct(state, subject, realised, publisher).await {
            warn!(%host, error = &e as &dyn std::error::Error, "the generation did not reach the cluster");
            return self
                .attempt(state, subject, Outcome::Failed, publisher)
                .await;
        }
        info!(%host, "deployed");
        Ok(())
    }

    /// Makes the generation reachable and tells the host to converge on it.
    ///
    /// The closure's path info and the blobs it names, this host's sealed
    /// blobs, and the `Deploy` that names both.
    async fn instruct(
        &self,
        state: &mut State,
        subject: &Subject<'_>,
        realised: Realised,
        publisher: &Log,
    ) -> Result<()> {
        let Subject {
            at,
            host,
            endpoint,
            digest,
        } = subject;
        let Realised { path, root } = realised;
        // The closure's path info first, then the tags that root the blobs it
        // names: before those records land nothing outlives the process, so an
        // abandoned build leaves no bytes a sweep cannot account for.
        let mut closure = Pins::default();
        let path_infos = self.edge.ingest(&mut closure, &path).await?;
        publisher.publish_all(&path_infos).await?;
        closure.persist(&self.store).await?;
        // The blobs hold the bytes now; nix may collect its own copy.
        drop(root);

        let mut sealed = Pins::default();
        let secrets = self.secrets(at, host, &mut sealed).await?;

        let topology = at.lock.to_topology();
        let event = Event::from(Deploy {
            endpoint: endpoint.as_bytes().to_vec(),
            rev: at.rev.to_string(),
            digest: digest.as_bytes().to_vec(),
            store_path: path.display().to_string(),
            // Empty until the app cycle builds components.
            apps: Vec::new(),
            secrets,
            topology: Some(Topology::new(&topology.log, &topology.object)),
        });
        let at = publisher.publish(&event).await?;
        state.fold(Record::from_parts(at, event));
        // One rule for both handoffs, the one [`Pins`] documents: a blob is
        // rooted once the record naming it is on the log. The `Deploy` is the
        // sealed blobs' only record, so it lands first and they root behind
        // it.
        sealed.persist(&self.store).await?;
        Ok(())
    }

    /// Records the attempt: every one gets a record, so a failure is as
    /// visible as a success and out-of-date stays derivable.
    async fn attempt(
        &self,
        state: &mut State,
        subject: &Subject<'_>,
        outcome: Outcome,
        publisher: &Log,
    ) -> Result<()> {
        let event = Event::from(protocol::Build {
            endpoint: subject.endpoint.as_bytes().to_vec(),
            rev: subject.at.rev.to_string(),
            digest: subject.digest.as_bytes().to_vec(),
            outcome: outcome.into(),
        });
        let at = publisher.publish(&event).await?;
        state.fold(Record::from_parts(at, event));
        Ok(())
    }

    /// Ingests every sealed blob this host carries: the blob a `Deploy`
    /// names and where it lands.
    ///
    /// The lock answers which blobs those are; this maps them into the
    /// `Deploy`.
    async fn secrets(&self, at: &Resolved, host: &Name, pins: &mut Pins) -> Result<Vec<Secret>> {
        let mut secrets = Vec::new();
        for (path, bytes) in at.cluster.sealed_for(&at.lock, host)? {
            let blob = object::ingest::sealed(&self.store, pins, bytes).await?;
            secrets.push(Secret {
                path,
                blob: blob.as_bytes().to_vec(),
            });
        }
        Ok(secrets)
    }
}

/// Publishes every item a build produced, keyed by its digest.
///
/// The backlog is drained past a publish that failed, so a log that stopped
/// answering cannot stall the build behind a full channel; the pass fails on
/// the terminator instead.
async fn words(publisher: &Log, digest: &Hash, mut backlog: Receiver<proc::Item>) {
    while let Some(item) = backlog.recv().await {
        match item {
            proc::Item::Line { stream, text } => {
                let stream = match stream {
                    proc::Stream::Stdout => Stream::Stdout,
                    proc::Stream::Stderr => Stream::Stderr,
                };
                line(publisher, digest, stream, &text).await;
            }
            // The exit rides back in the edge's own answer, which is what
            // decides the outcome.
            proc::Item::Exit(_) => {}
        }
    }
}

/// Publishes one line of a build's words.
///
/// A line that does not reach the log is warned about and dropped: the
/// attempt's verdict is the `Build` record, and holding the build for its own
/// commentary would trade the generation for the transcript.
async fn line(publisher: &Log, digest: &Hash, stream: Stream, text: &str) {
    let output = Output {
        digest: digest.as_bytes().to_vec(),
        kind: Some(output::Kind::Line(Line {
            stream: stream.into(),
            text: text.to_owned(),
        })),
    };
    if let Err(e) = publisher.publish_all([&output]).await {
        warn!(
            error = &e as &dyn std::error::Error,
            "publishing a build's words"
        );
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
    use belmont_log::{At, Log};
    use futures_util::future::BoxFuture;
    use lock::{Cluster, Lock};
    use object::{Policy, Retention, Store};
    use proc::Item;
    use protocol::{PathInfo, event};
    use tokio::sync::mpsc::Sender;

    use super::*;
    use crate::edge::{Edge, GcRoot, Realised, Resolved};

    // The revisions the fixture remote answers with, in the order a test
    // moves main through them.
    const REVS: [&str; 2] = [
        "e4bae1bd10c9c57b2cf517953ab70060a828ee6f",
        "1111111111111111111111111111111111111111",
    ];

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
    #[derive(Clone)]
    struct Fake(std::sync::Arc<Script>);

    struct Script {
        head: Mutex<Rev>,
        // Whether the revision's tree is fetched at all.
        fetches: Mutex<bool>,
        // Whether the fetched revision resolves to a verified cluster.
        resolves: Mutex<bool>,
        // Whether the store takes a built closure.
        ingests: Mutex<bool>,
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
                ingests: Mutex::new(true),
                endings: Mutex::new(BTreeMap::new()),
                built: Mutex::new(Vec::new()),
            }))
        }

        // Returns every host built, in order.
        fn built(&self) -> Vec<String> {
            self.0.built.lock().expect("the built hosts").clone()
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
                let cluster = cluster();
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

        fn ingest<'a>(
            &'a self,
            _pins: &'a mut Pins,
            toplevel: &'a Path,
        ) -> BoxFuture<'a, Result<Vec<PathInfo>>> {
            Box::pin(async move {
                if !*self.0.ingests.lock().expect("the ingest") {
                    return Err(object::Error::Record(format!(
                        "the store did not take {}",
                        toplevel.display()
                    ))
                    .into());
                }
                let store_hash = toplevel
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.split_once('-'))
                    .map(|(hash, _)| hash.to_owned())
                    .expect("a store path");
                Ok(vec![PathInfo {
                    store_path: toplevel.display().to_string(),
                    store_hash,
                    nar_hash: "sha256-x".into(),
                    nar_size: 1,
                    references: Vec::new(),
                    signatures: Vec::new(),
                    ca: None,
                    blob: vec![0x0b; 32],
                }])
            })
        }

        // A scripted edge links nothing, so there is nothing to release.
        fn release(&self, _lock: &Lock) -> Result<()> {
            Ok(())
        }
    }

    // Returns the toplevel a scripted build answers with: a store path whose
    // hash is the host's own name, so one host's records are another's
    // neighbours.
    fn toplevel(host: &Name) -> PathBuf {
        let hash: String = host
            .as_str()
            .chars()
            .chain(std::iter::repeat('0'))
            .take(32)
            .collect();
        PathBuf::from(format!("/nix/store/{hash}-{host}"))
    }

    // Returns the lock crate's committed data repo, read as the workspace's
    // authored ground truth.
    //
    // Nothing here writes to it.
    fn cluster() -> Cluster {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../lock/tests/fixture/clusters/dev");
        Cluster::open(&dir).expect("the fixture cluster opens")
    }

    // Returns its committed lock, through the one verification.
    fn locked() -> Lock {
        cluster().lock().expect("the fixture lock verifies")
    }

    // Returns `name` as a host name.
    fn host(name: &str) -> Name {
        name.parse().expect("a host name")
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

    // Returns a builder over a scratch store, with `edge` in nix's place.
    async fn service(broker: &Broker, dir: &Path, edge: Fake) -> Builder {
        let addr = broker.addr;
        let dial = object::dial(move || async move {
            Ok(Log::open(At::Local(addr.to_string(), Broker::account())).await?)
        });
        let store = Store::open(dir, Policy::new(dial, Retention::Rooted))
            .await
            .expect("the blob store");
        Builder::with(store, std::sync::Arc::new(edge))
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
                match record.payload.kind {
                    Some(event::Kind::Head(head)) => seen.heads.push(head),
                    Some(event::Kind::Build(build)) => seen.builds.push(build),
                    Some(event::Kind::Deploy(deploy)) => seen.deploys.push(deploy),
                    Some(event::Kind::Refusal(refusal)) => seen.refusals.push(refusal),
                    Some(event::Kind::Status(_)) | None => {}
                }
            }
            seen
        }

        // Returns every recorded outcome, in log order.
        fn outcomes(&self) -> Vec<Outcome> {
            self.builds
                .iter()
                .map(|build| Outcome::try_from(build.outcome).expect("a build outcome"))
                .collect()
        }
    }

    // Returns the output topic, in order.
    async fn output(log: &Log) -> Vec<Output> {
        log.replay::<Output>()
            .await
            .expect("the output topic")
            .into_iter()
            .map(|record| record.payload)
            .collect()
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

    // One connection serialises every exchange on it, so a fold handed its
    // publisher's own handle would stall its tail behind every publish. The
    // obligation is a refusal at the boundary rather than prose.
    #[tokio::test]
    async fn follow_on_one_connection_is_refused() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let builder = service(&broker, dir.path(), Fake::new()).await;
        let log = scratch(&broker).await;
        let err = builder.follow(&log, log.clone()).await.unwrap_err();
        assert_eq!(err.to_string(), "expected two connections, found one");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn moving_head_is_published_as_a_head_event() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let edge = Fake::new();
        let builder = service(&broker, dir.path(), edge.clone()).await;
        let seen = until(&builder, &broker, "the head", |seen| !seen.heads.is_empty()).await;
        assert_eq!(seen.heads[0].rev, REVS[0]);

        edge.moves(REVS[1]);
        let seen = until(&builder, &broker, "the moved head", |seen| {
            seen.heads.len() > 1
        })
        .await;
        assert_eq!(
            seen.heads
                .iter()
                .map(|head| head.rev.as_str())
                .collect::<Vec<_>>(),
            REVS
        );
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
            .find(|deploy| deploy.endpoint == endpoint.as_bytes())
            .expect("dev-3's instruction");
        assert_eq!(deploy.digest, digest.as_bytes());
        assert_eq!(deploy.rev, REVS[0]);
        assert!(
            deploy.store_path.ends_with("-dev-3"),
            "{}",
            deploy.store_path
        );
        assert!(deploy.apps.is_empty());
        let topology = deploy.topology.as_ref().expect("the topology");
        assert_eq!(topology.log_endpoints().unwrap().len(), 1);
        assert_eq!(topology.object_endpoints().unwrap().len(), 1);

        // Placement is permission: dev-3 carries the root-owned secret and
        // its own user's, local-server carries the root-owned one alone.
        let places: Vec<&str> = deploy.secrets.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(
            places,
            [
                "/var/lib/secrets/token",
                "/home/dyl/.config/git/credentials"
            ]
        );
        assert!(deploy.secrets.iter().all(|s| s.blob.len() == 32));
        let other = seen
            .deploys
            .iter()
            .find(|deploy| deploy.endpoint != endpoint.as_bytes())
            .expect("local-server's instruction");
        assert_eq!(other.secrets.len(), 1);

        // One PathInfo per store path of each closure.
        let path_infos = scratch(&broker).await;
        let published = path_infos.replay::<PathInfo>().await.unwrap();
        assert_eq!(published.len(), 2);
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
                .publish(&Event::from(protocol::Build {
                    endpoint: endpoint.as_bytes().to_vec(),
                    rev: REVS[0].into(),
                    digest: digest.as_bytes().to_vec(),
                    outcome: Outcome::Built.into(),
                }))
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
                .publish(&Event::from(protocol::Build {
                    endpoint: endpoint.as_bytes().to_vec(),
                    rev: REVS[0].into(),
                    digest: digest.as_bytes().to_vec(),
                    outcome: Outcome::Failed.into(),
                }))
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
    // rather than a rebuild per trigger.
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
        let fake = Fake::new();
        fake.resolves(false);
        let builder = service(&broker, dir.path(), fake.clone()).await;
        let edge = fake;
        let seen = until(&builder, &broker, "the refusal", |seen| {
            !seen.refusals.is_empty()
        })
        .await;
        assert_eq!(seen.refusals[0].rev, REVS[0]);
        assert!(seen.refusals[0].detail.contains("does not verify"));

        tokio::time::sleep(Duration::from_millis(500)).await;
        let seen = Seen::new(&scratch(&broker).await).await;
        assert_eq!(seen.refusals.len(), 1);
        assert!(seen.builds.is_empty());
        assert!(edge.built().is_empty());

        // The repo moves: the new revision is resolved on its own terms.
        edge.resolves(true);
        edge.moves(REVS[1]);
        let seen = until(&builder, &broker, "the healed revision", |seen| {
            seen.deploys.len() == 2
        })
        .await;
        assert!(seen.deploys.iter().all(|deploy| deploy.rev == REVS[1]));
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
        let seen = until(&builder, &broker, "the head", |seen| !seen.heads.is_empty()).await;
        assert_eq!(seen.heads[0].rev, REVS[0]);

        tokio::time::sleep(Duration::from_millis(500)).await;
        let seen = Seen::new(&scratch(&broker).await).await;
        assert!(seen.refusals.is_empty(), "{:?}", seen.refusals);
        assert!(seen.builds.is_empty());
        assert!(edge.built().is_empty(), "{:?}", edge.built());

        // The fetch answers again. Main has not moved, so the revision it is
        // still sitting on is the one that builds.
        edge.fetches(true);
        let seen = until(&builder, &broker, "the refetched revision", |seen| {
            seen.deploys.len() == 2
        })
        .await;
        assert!(seen.deploys.iter().all(|deploy| deploy.rev == REVS[0]));
        assert!(seen.refusals.is_empty(), "{:?}", seen.refusals);
    }

    // A digest with no `Build` record is work on every trigger and the backoff
    // is keyed on that record, so an attempt published behind the terminator is
    // an attempt a failed terminator erases, leaving the host rebuilding on
    // every trigger with nothing pacing it. The pass publishes the record
    // first, so a terminator implies a record: the digests carrying an `End`
    // are a subset of those carrying a `Build`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_closed_stream_implies_a_recorded_attempt() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::new();
        fake.ends("dev-3", Ending::Failed);
        fake.ends("local-server", Ending::Unstarted);
        let builder = service(&broker, dir.path(), fake).await;
        let seen = until(&builder, &broker, "both attempts", |seen| {
            seen.builds.len() == 2
        })
        .await;

        let recorded: HashSet<Vec<u8>> =
            seen.builds.into_iter().map(|build| build.digest).collect();
        let closed: HashSet<Vec<u8>> = output(&scratch(&broker).await)
            .await
            .into_iter()
            .filter(|published| matches!(published.kind, Some(output::Kind::End(_))))
            .map(|published| published.digest)
            .collect();
        assert_eq!(closed.len(), 2);
        assert!(
            closed.is_subset(&recorded),
            "a stream closed for a digest with no attempt: {closed:?} against {recorded:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn every_attempt_closes_its_output_stream() {
        let broker = Broker::start();
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::new();
        fake.ends("dev-3", Ending::Failed);
        fake.ends("local-server", Ending::Unstarted);
        let builder = service(&broker, dir.path(), fake).await;
        let seen = until(&builder, &broker, "both attempts", |seen| {
            seen.builds.len() == 2
        })
        .await;
        assert_eq!(seen.outcomes(), [Outcome::Failed, Outcome::Failed]);
        assert!(seen.deploys.is_empty());

        let lock = locked();
        let published = output(&scratch(&broker).await).await;
        for (name, words) in [("dev-3", "error: builder"), ("local-server", "embedded")] {
            let (digest, _) = declared(&lock, name);
            let stream: Vec<&Output> = published
                .iter()
                .filter(|output| output.digest == digest.as_bytes())
                .collect();
            let ends = stream
                .iter()
                .filter(|output| matches!(output.kind, Some(output::Kind::End(_))))
                .count();
            assert_eq!(ends, 1, "{name}");
            assert!(
                matches!(
                    stream.last().map(|o| &o.kind),
                    Some(Some(output::Kind::End(_)))
                ),
                "{name}: {stream:?}"
            );
            let lines: Vec<String> = stream
                .iter()
                .filter_map(|output| match &output.kind {
                    Some(output::Kind::Line(line)) => Some(line.text.clone()),
                    Some(output::Kind::End(_)) | None => None,
                })
                .collect();
            assert!(
                lines.iter().any(|line| line.contains(words)),
                "{name}: {lines:?}"
            );
        }
    }
}
