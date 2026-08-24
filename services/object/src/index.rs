//! The index: the path-info and event topics folded into what the service
//! knows. Every derived question is a query over this state, never a
//! transition, so any replay order converges: a narinfo, the rooted set,
//! grace, or a deploy whose closure the log does not describe.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::error::Result;
use belmont_log::{Fold, Latest, Log, Published, Record};
use identity::EndpointId;
use iroh_blobs::Hash;
use protocol::{Digest, Event, PathInfo, StorePath};

/// What the service knows, shared between the read that writes it and the
/// readers beside it.
///
/// The lock is held for one question at a time and never handed out, so the
/// index answers in values: the fold's handlers are sync, which is what makes
/// a std lock the right one here.
#[derive(Clone, Debug, Default)]
pub(crate) struct Index(Arc<RwLock<State>>);

impl Index {
    /// Returns what `ask` derives from the folded state.
    ///
    /// The crate's one read of the lock; every question below is one call of
    /// it, so the guard never leaves this impl.
    fn ask<T>(&self, ask: impl FnOnce(&State) -> T) -> T {
        ask(&self.0.read().expect("index lock"))
    }

    /// Applies `fold` to the folded state.
    ///
    /// The crate's one write of the lock, taken by [`reduce`]'s handlers
    /// alone: the fold is the only writer, and the readers beside it query.
    fn fold(&self, fold: impl FnOnce(&mut State)) {
        fold(&mut self.0.write().expect("index lock"));
    }

    /// Returns the blob a store hash's path info names.
    pub(crate) fn blob(&self, store_hash: &Digest) -> Option<Hash> {
        self.ask(|state| state.path_info(store_hash).map(blob))
    }

    /// Returns the path info for a store hash, as the cache renders it.
    pub(crate) fn path_info(&self, store_hash: &Digest) -> Option<PathInfo> {
        self.ask(|state| state.path_info(store_hash).cloned())
    }

    /// Returns the closures this host must hold: the hash sequence the newest
    /// Deploy per host names.
    ///
    /// The fetch list's reader, and no window enters it: publication time
    /// alone decides which deploy per host is the newest. A closure the walk
    /// could not finish is fetched all the same, because what names it is the
    /// `Deploy` and not the path infos below it.
    pub(crate) fn rooted(&self) -> BTreeSet<Hash> {
        self.ask(|state| state.reached(Duration::ZERO, state.newest).rooted)
    }

    /// Returns what must live once the mark reaches its fixpoint, and the
    /// rooting deploys that held it short of one otherwise.
    ///
    /// The sweep's reader. A rooting deploy the walk could not finish leaves
    /// store paths the running generation needs outside the kept set, and a
    /// sweep on that mark deletes bytes no host can fetch back.
    pub(crate) fn liveness(&self, grace: Duration) -> Result<Live, Vec<Held>> {
        self.ask(|state| state.liveness(grace, state.newest))
    }

    /// Empties the folded state, for the round that is about to replay into
    /// it.
    ///
    /// Offsets are the broker's own and a log that rewound restarts them, so a
    /// state carried into a fresh replay keeps records at offsets the log no
    /// longer holds and answers from them forever.
    pub(crate) fn clear(&self) {
        self.fold(|state| *state = State::default());
    }

    /// Returns whether the fold read any deploy at all.
    ///
    /// The deploys root everything a host holds, so this is what the sweep
    /// asks before it marks.
    pub(crate) fn deployed(&self) -> bool {
        self.ask(|state| !state.deploys.is_empty())
    }
}

/// This reader's name at the broker.
///
/// The fold commits no position and recovers by replay, so the name only has to
/// be its own.
const CONSUMER: &str = "object";

/// What the two topics fold to: the newest path info per store path, and
/// every deploy per host.
#[derive(Debug, Default, PartialEq)]
struct State {
    /// The newest publication time this read has observed, across both topics:
    /// the log's own clock.
    ///
    /// Every window is measured against it, so no host clock enters a decision
    /// here and a suspended VM, a dead RTC or an NTP step moves nothing. It is
    /// a lower bound on the broker's own now, so a window it decides is long
    /// rather than short.
    newest: Published,
    /// The path-info topic by store hash, newest record per hash.
    path_infos: HashMap<Digest, Latest<PathInfo>>,
    /// Every Deploy per host endpoint, keyed by log offset.
    ///
    /// The newest roots, and the rest are supersession history the grace window
    /// reads.
    deploys: BTreeMap<EndpointId, BTreeMap<u64, Record<Generation>>>,
    /// The blob the newest attempt per host recorded its transcript in.
    ///
    /// A build's words are a value, addressed by the attempt that produced
    /// them: the newest attempt roots its transcript and a superseded one
    /// releases it. Absent where the store did not take the words.
    transcripts: BTreeMap<EndpointId, Latest<Option<Hash>>>,
}

/// One host's generation, as a Deploy names it: the toplevel the closure is
/// walked from, and the hash sequence its bytes are one object under.
#[derive(Debug, PartialEq)]
pub(crate) struct Generation {
    /// The `/nix/store` toplevel the references walk starts at.
    store_path: StorePath,
    /// The hash sequence over every member blob.
    closure: Hash,
}

/// What the fold says must live, in the blob store's own addresses: the mark
/// half of mark-and-sweep, and the closures an object host works from.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Live {
    /// Every blob that must survive the sweep: the members of every closure
    /// the deploys reach, the hash sequences naming them, and whatever a
    /// window still stands behind.
    pub(crate) keep: HashSet<Hash>,
    /// The hash sequences the newest Deploy per host names: what an object
    /// host holds, each one fetched, held and kept as a single object.
    pub(crate) rooted: BTreeSet<Hash>,
    /// Superseded deploys inside their grace window whose closures the walk
    /// could not finish.
    ///
    /// Every store path the walk did not reach leaves the window early, which
    /// costs retention completeness. A superseded closure is one no running
    /// generation names, so a sweep on this mark stays safe. A rooting deploy
    /// the walk could not finish is the other class and never reaches here:
    /// [`State::liveness`] returns it as an error.
    pub(crate) held: Vec<Held>,
}

/// One deploy whose closure reaches store paths the log does not describe.
#[derive(Debug, PartialEq)]
pub(crate) struct Held {
    /// The host the deploy names.
    pub(crate) endpoint: EndpointId,
    /// The toplevel it names.
    pub(crate) store_path: StorePath,
    /// The store hashes the walk reached that the fold holds no path info for.
    ///
    /// A path info is absent two ways: no record was published for it, or the
    /// record that was does not read as the message its topic carries, which
    /// [`Fold::on`] warns about and skips.
    pub(crate) missing: Vec<Digest>,
}

/// Prints the deploy and the store hashes under it the fold holds no path info
/// for: the `found` half of a refusal.
impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "`{}` deployed to {}, with no path info for {}",
            self.store_path,
            self.endpoint,
            self.missing
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

impl State {
    /// Folds one record's publication time in: the newest the log has handed
    /// this read, which is the instant every window is measured against.
    fn advance(&mut self, published: Published) {
        self.newest = self.newest.max(published);
    }

    /// Folds one path info in, keyed by its own store path's digest: the newest
    /// wins whole.
    ///
    /// The store hash fixes the path's content but not the rest of its
    /// narinfo, because two ingests of one path can differ in the `Sig` lines
    /// the upstream cache supplied, so the fold serves what the latest ingest
    /// read rather than what the first one did.
    fn observe(&mut self, record: Record<PathInfo>) {
        self.path_infos
            .entry(*record.payload.store_hash())
            .or_default()
            .observe(record);
    }

    /// Folds one attempt's transcript in, keyed by the host it built.
    ///
    /// The offset totally orders a host's attempts on the one event topic, so
    /// insertion order cannot matter.
    fn attempt(&mut self, endpoint: EndpointId, transcript: Record<Option<Hash>>) {
        self.transcripts
            .entry(endpoint)
            .or_default()
            .observe(transcript);
    }

    /// Folds one deploy in, keyed by the endpoint it names.
    ///
    /// The offset totally orders a host's deploys on the one event topic, so
    /// insertion order cannot matter.
    fn deploy(&mut self, endpoint: EndpointId, target: Record<Generation>) {
        self.deploys
            .entry(endpoint)
            .or_default()
            .insert(target.offset, target);
    }

    /// Returns the path info for a store hash, newest record per hash.
    fn path_info(&self, store_hash: &Digest) -> Option<&PathInfo> {
        self.path_infos.get(store_hash).and_then(Latest::get)
    }

    /// Returns what must live once the mark reaches its fixpoint, and the
    /// rooting deploys that held it short of one otherwise.
    fn liveness(&self, grace: Duration, now: Published) -> Result<Live, Vec<Held>> {
        let (live, rooting) = self.mark(grace, now);
        if rooting.is_empty() {
            Ok(live)
        } else {
            Err(rooting)
        }
    }

    /// Returns what the mark reached, whether or not it reached a fixpoint.
    fn reached(&self, grace: Duration, now: Published) -> Live {
        self.mark(grace, now).0
    }

    /// Marks from every deploy: the newest Deploy per host roots its closure —
    /// the hash sequence it names and the transitive closure over the
    /// references graph — and every rooting deploy the walk could not finish
    /// rides out beside it.
    ///
    /// A superseded closure is kept until `grace` after the publication time of
    /// the deploy that superseded it; a never-deployed path until `grace` after
    /// its newest publication. `now` is the log's own newest instant, so every
    /// comparison here is publication time against publication time and no
    /// clock but the broker's decides anything.
    fn mark(&self, grace: Duration, now: Published) -> (Live, Vec<Held>) {
        let mut live = Live::default();
        let mut rooting = Vec::new();
        for (endpoint, targets) in &self.deploys {
            let mut superseded_by: Option<Published> = None;
            for target in targets.values().rev() {
                let generation = &target.payload;
                match superseded_by {
                    None => {
                        live.rooted.insert(generation.closure);
                        live.keep.insert(generation.closure);
                        rooting.extend(self.walk(*endpoint, generation, &mut live.keep));
                    }
                    Some(published) if published + grace > now => {
                        live.keep.insert(generation.closure);
                        let held = self.walk(*endpoint, generation, &mut live.keep);
                        live.held.extend(held);
                    }
                    Some(_) => {}
                }
                superseded_by = Some(target.published);
            }
        }
        // A path info published and not yet deployed: its own window, which is
        // what carries a closure from the ingest that published it to the
        // deploy that roots it.
        live.keep.extend(
            self.path_infos
                .values()
                .filter(|latest| latest.published().is_some_and(|at| at + grace > now))
                .filter_map(Latest::get)
                .map(blob),
        );
        // The newest attempt per host keeps its transcript, under every
        // window: the record naming it is what roots it, which is the rule the
        // closures follow.
        live.keep.extend(
            self.transcripts
                .values()
                .filter_map(|latest| latest.get().copied().flatten()),
        );
        (live, rooting)
    }

    /// Walks one generation's closure over the references graph into `keep`,
    /// and returns the deploy when the walk reached store paths the log does
    /// not describe.
    ///
    /// The graph is the log's, not the store's: a host holding one member of a
    /// closure and not its hash sequence — every host's binary cache, reading
    /// nars through one at a time — is a host whose blobs only this walk
    /// reaches.
    fn walk(
        &self,
        endpoint: EndpointId,
        generation: &Generation,
        keep: &mut HashSet<Hash>,
    ) -> Option<Held> {
        let mut missing = Vec::new();
        let mut queue = vec![*generation.store_path.digest()];
        let mut seen = HashSet::new();
        while let Some(hash) = queue.pop() {
            if !seen.insert(hash) {
                continue;
            }
            let Some(info) = self.path_info(&hash) else {
                missing.push(hash);
                continue;
            };
            queue.extend(info.references.iter().map(|path| *path.digest()));
            keep.insert(blob(info));
        }
        (!missing.is_empty()).then(|| Held {
            endpoint,
            store_path: generation.store_path.clone(),
            missing,
        })
    }
}

/// Returns the blob a path info's nar bytes live in, in the blob store's own
/// spelling of an address.
fn blob(info: &PathInfo) -> Hash {
    Hash::from(*info.blob.as_bytes())
}

/// Returns the service's one read of the log: the deploys that root a
/// closure, and the path info they root.
///
/// The event topic is registered first, and [`Fold::replay`] drains in
/// registration order: the referencing topic before the referenced one. The
/// builder publishes a closure's path infos before the `Deploy` that roots
/// them, so a `Deploy` this read observed was published before the path-info
/// drain that follows it, and its closure is in the records that drain names.
fn reduce(index: Index) -> Fold<Index> {
    Fold::new(index)
        .on::<Event>(|index: &mut Index, record| {
            let (envelope, event) = record.into_parts();
            index.fold(|state| {
                state.advance(envelope.published);
                match event {
                    Event::Deploy(deploy) => state.deploy(
                        deploy.endpoint,
                        Record::from_parts(
                            envelope,
                            Generation {
                                store_path: deploy.store_path,
                                closure: Hash::from(*deploy.closure.as_bytes()),
                            },
                        ),
                    ),
                    Event::Build(build) => state.attempt(
                        build.endpoint,
                        Record::from_parts(
                            envelope,
                            build.transcript.map(|blob| Hash::from(*blob.as_bytes())),
                        ),
                    ),
                    Event::Head(_) | Event::Status(_) | Event::Refusal(_) => {}
                }
            });
        })
        .on::<PathInfo>(|index: &mut Index, record| {
            index.fold(|state| {
                state.advance(record.published);
                state.observe(record);
            });
        })
}

/// Replays both topics into `index`, then keeps folding, forever.
///
/// No position is committed anywhere: the round replays from offset zero into
/// an empty state, so what the index answers is a function of the log this
/// round reached. The state the last round left stands until this one has a
/// connection, which is the whole of what the index retains across an outage.
pub(crate) async fn follow(log: &Log, index: Index) -> Result<()> {
    index.clear();
    Ok(reduce(index).follow(log, CONSUMER).await?)
}

/// Returns a bounded replay into an index of its own.
///
/// The read GC marks against, so a sweep never judges a live fold caught
/// mid-batch. The drain order [`reduce`] fixes makes every deploy this replay
/// cannot resolve one the log does not describe, rather than one whose records
/// are still arriving.
pub(crate) async fn replay(log: &Log) -> Result<Index> {
    Ok(reduce(Index::default()).replay(log).await?)
}

#[cfg(test)]
mod tests {
    use protocol::Payload;

    use super::*;

    const GRACE: Duration = Duration::from_hours(24 * 7);

    fn digest(n: u8) -> Digest {
        format!("{}{n:x}", "h".repeat(31))
            .parse()
            .expect("a store path digest")
    }

    fn path(n: u8) -> StorePath {
        format!("/nix/store/{}-pkg-{n}", digest(n))
            .parse()
            .expect("a store path")
    }

    // The blob one store path's nar lives in.
    fn blob_of(n: u8) -> Hash {
        Hash::from([n; 32])
    }

    // The hash sequence one deploy names, distinct from every member blob:
    // nothing in the references graph reaches it, so only the deploy that
    // names it keeps it.
    fn sequence(n: u8) -> Hash {
        Hash::from([n | 0x80; 32])
    }

    // The blob one attempt's transcript lives in, distinct from every member
    // blob and every hash sequence.
    fn transcript(n: u8) -> Hash {
        Hash::from([n | 0x40; 32])
    }

    fn path_info(n: u8, refs: &[u8]) -> PathInfo {
        PathInfo {
            store_path: path(n),
            nar_hash: format!("sha256-{n}"),
            nar_size: u64::from(n) * 100,
            references: refs.iter().map(|m| path(*m)).collect(),
            signatures: vec![format!("cluster:{n}")],
            ca: None,
            blob: protocol::Hash::from([n; 32]),
        }
    }

    // Folds one path info in, as the reduce does.
    fn observe(state: &mut State, info: PathInfo, offset: u64, ts: u64) {
        state.observe(Record {
            offset,
            published: Published::micros(ts),
            payload: info,
        });
    }

    // Folds one deploy in, as the reduce does: the toplevel it names and the
    // hash sequence its bytes are one object under.
    fn deploy(
        state: &mut State,
        endpoint: EndpointId,
        store_path: StorePath,
        closure: Hash,
        offset: u64,
        ts: u64,
    ) {
        state.deploy(
            endpoint,
            Record {
                offset,
                published: Published::micros(ts),
                payload: Generation {
                    store_path,
                    closure,
                },
            },
        );
    }

    // Folds one attempt's transcript in, as the reduce does.
    fn attempt(
        state: &mut State,
        endpoint: EndpointId,
        transcript: Option<Hash>,
        offset: u64,
        ts: u64,
    ) {
        state.attempt(
            endpoint,
            Record {
                offset,
                published: Published::micros(ts),
                payload: transcript,
            },
        );
    }

    // Returns the instant `micros` past the epoch, as a publication time.
    fn at(micros: u64) -> Published {
        Published::micros(micros)
    }

    fn endpoint(n: u8) -> EndpointId {
        identity::SecretKey::from_bytes(&[n; 32]).public()
    }

    // The kept set as the addresses that made it, sorted, for a plain
    // assertion.
    fn kept(live: &Live) -> BTreeSet<Hash> {
        live.keep.iter().copied().collect()
    }

    // 1 to 2 to 3 with 4 beside them, deployed at 1. The deploy keeps the whole
    // references closure and the hash sequence naming it; the bystander only
    // has publication-time grace.
    #[test]
    fn newest_deploy_keeps_the_references_closure_and_the_sequence_naming_it() {
        let mut state = State::default();
        observe(&mut state, path_info(1, &[2]), 0, 100);
        observe(&mut state, path_info(2, &[3, 2]), 1, 100);
        observe(&mut state, path_info(3, &[]), 2, 100);
        observe(&mut state, path_info(4, &[]), 3, 100);
        deploy(&mut state, endpoint(b'a'), path(1), sequence(1), 0, 200);

        let live = state
            .liveness(GRACE, at(300))
            .expect("every closure walked");
        assert!(live.held.is_empty());
        assert_eq!(live.rooted, BTreeSet::from([sequence(1)]));
        assert_eq!(
            kept(&live),
            BTreeSet::from([sequence(1), blob_of(1), blob_of(2), blob_of(3), blob_of(4)])
        );

        // Past every window, the bystander leaves and the closure stands.
        let live = state.reached(GRACE, at(301) + GRACE);
        assert_eq!(
            kept(&live),
            BTreeSet::from([sequence(1), blob_of(1), blob_of(2), blob_of(3)])
        );
    }

    // What an object host holds is the closures, and no clock enters that:
    // publication time alone decides which deploy per host is the newest.
    #[test]
    fn the_closures_an_object_host_holds_need_no_clock_and_no_window() {
        let mut state = State::default();
        observe(&mut state, path_info(1, &[2]), 0, 100);
        observe(&mut state, path_info(2, &[]), 1, 100);
        observe(&mut state, path_info(4, &[]), 2, 100);
        deploy(&mut state, endpoint(b'a'), path(1), sequence(1), 0, 200);

        assert_eq!(
            state.reached(GRACE, at(300)).rooted,
            state
                .reached(Duration::ZERO, Published::micros(u64::MAX))
                .rooted
        );
        assert_eq!(
            state.reached(GRACE, at(300)).rooted,
            BTreeSet::from([sequence(1)])
        );
    }

    // The window is the superseding deploy's publication time plus the grace,
    // and a path the new closure still references is kept by it whatever
    // happens to the old one.
    #[test]
    fn superseded_closure_keeps_its_window_and_shared_paths_stay_kept() {
        let mut state = State::default();
        observe(&mut state, path_info(1, &[2]), 0, 100);
        observe(&mut state, path_info(2, &[]), 1, 100);
        observe(&mut state, path_info(5, &[2]), 2, 100);
        deploy(&mut state, endpoint(b'a'), path(1), sequence(1), 0, 1000);
        deploy(&mut state, endpoint(b'a'), path(5), sequence(5), 1, 2000);

        let live = state
            .liveness(GRACE, at(3000))
            .expect("every closure walked");
        assert!(live.held.is_empty());
        assert_eq!(live.rooted, BTreeSet::from([sequence(5)]));
        assert_eq!(
            kept(&live),
            BTreeSet::from([sequence(5), blob_of(5), blob_of(2), sequence(1), blob_of(1),])
        );

        // Grace elapsed: the superseded closure and its sequence are released;
        // the newest closure stands.
        let live = state.reached(GRACE, at(2001) + GRACE);
        assert_eq!(
            kept(&live),
            BTreeSet::from([sequence(5), blob_of(5), blob_of(2)])
        );

        // And with no window at all, which is every host's rule, supersession
        // releases them the moment it lands.
        let live = state.reached(Duration::ZERO, at(3000));
        assert_eq!(
            kept(&live),
            BTreeSet::from([sequence(5), blob_of(5), blob_of(2)])
        );
    }

    // A toplevel whose record the fold refuses strands the closure below it:
    // the walk cannot traverse a path info the fold never held, so the
    // referenced path is never kept. The mark is short of its fixpoint, and the
    // sweep's reader refuses it while the fetch list's reader takes what it
    // reached.
    #[test]
    fn a_rooting_deploy_the_walk_cannot_finish_refuses_the_mark() {
        let mut state = State::default();
        // The referenced path is well formed and folded; its toplevel is not.
        observe(&mut state, path_info(2, &[]), 0, 100);
        deploy(&mut state, endpoint(b'a'), path(1), sequence(1), 0, 200);

        assert_eq!(
            state.liveness(Duration::ZERO, at(300)),
            Err(vec![Held {
                endpoint: endpoint(b'a'),
                store_path: path(1),
                missing: vec![digest(1)],
            }])
        );
        // The sequence is kept all the same — the deploy names it, and it is
        // what a replica fetches the missing members through.
        let live = state.reached(Duration::ZERO, at(300));
        assert_eq!(kept(&live), BTreeSet::from([sequence(1)]));
        assert_eq!(live.rooted, BTreeSet::from([sequence(1)]));

        // The toplevel's record lands, and the mark reaches its fixpoint.
        observe(&mut state, path_info(1, &[2]), 1, 250);
        let live = state
            .liveness(Duration::ZERO, at(300))
            .expect("every closure walked");
        assert_eq!(
            kept(&live),
            BTreeSet::from([sequence(1), blob_of(1), blob_of(2)])
        );
    }

    // The other class: no running generation names a superseded closure, so a
    // walk that cannot finish one costs the grace window on the store paths it
    // never reached and nothing else.
    #[test]
    fn a_superseded_deploy_the_walk_cannot_finish_costs_only_its_window() {
        let mut state = State::default();
        observe(&mut state, path_info(5, &[]), 0, 100);
        deploy(&mut state, endpoint(b'a'), path(1), sequence(1), 0, 1000);
        deploy(&mut state, endpoint(b'a'), path(5), sequence(5), 1, 2000);

        let live = state
            .liveness(GRACE, at(3000))
            .expect("the rooting deploy walked whole");
        assert_eq!(live.rooted, BTreeSet::from([sequence(5)]));
        assert_eq!(
            live.held,
            vec![Held {
                endpoint: endpoint(b'a'),
                store_path: path(1),
                missing: vec![digest(1)],
            }]
        );
    }

    // Returns the index `state` is, as the readers below take it.
    fn index(state: State) -> Index {
        Index(Arc::new(RwLock::new(state)))
    }

    // The window runs on the log's own clock: the newest publication time the
    // read observed, and nothing else. An object host reads no clock, so a VM
    // resuming from suspend, an NTP step forward or a dead RTC moves no window
    // and collapses none — the state that would delete a closure another host
    // is mid-fetch on is unreachable rather than documented.
    #[test]
    fn the_window_runs_on_the_logs_clock_and_no_host_clock_enters_it() {
        let folded = || {
            let mut state = State::default();
            observe(&mut state, path_info(1, &[]), 0, 100);
            observe(&mut state, path_info(5, &[]), 1, 100);
            deploy(&mut state, endpoint(b'a'), path(1), sequence(1), 0, 1_000);
            deploy(&mut state, endpoint(b'a'), path(5), sequence(5), 1, 2_000);
            state
        };

        // The supersession is the newest record the log holds, so the closure
        // it superseded has its whole window ahead of it.
        let mut state = folded();
        state.advance(at(2_000));
        let live = index(state).liveness(GRACE).expect("every closure walked");
        assert!(live.keep.contains(&sequence(1)));
        assert_eq!(index(folded()).rooted(), BTreeSet::from([sequence(5)]));

        // The log moves past the window, and only then does it leave.
        let mut state = folded();
        state.advance(at(2_001) + GRACE);
        let live = index(state).liveness(GRACE).expect("every closure walked");
        assert!(!live.keep.contains(&sequence(1)));
        assert!(live.keep.contains(&sequence(5)));
    }

    // A build's words are a value the attempt that produced them names, so
    // the newest attempt per host roots its transcript under every window and
    // a superseded one releases it.
    #[test]
    fn the_newest_attempt_per_host_keeps_its_transcript() {
        let mut state = State::default();
        attempt(&mut state, endpoint(b'a'), Some(transcript(1)), 0, 100);
        attempt(&mut state, endpoint(b'b'), Some(transcript(2)), 1, 100);

        // No window at all, which is every host's rule.
        let live = state.reached(Duration::ZERO, at(200));
        assert_eq!(kept(&live), BTreeSet::from([transcript(1), transcript(2)]));

        // A newer attempt for one host supersedes that host's transcript
        // whole, and leaves the other's alone.
        attempt(&mut state, endpoint(b'a'), Some(transcript(3)), 2, 300);
        let live = state.reached(GRACE, at(400));
        assert_eq!(kept(&live), BTreeSet::from([transcript(3), transcript(2)]));

        // An attempt whose words the store did not take names nothing, and
        // releases what the attempt before it named.
        attempt(&mut state, endpoint(b'a'), None, 3, 500);
        let live = state.reached(GRACE, at(600));
        assert_eq!(kept(&live), BTreeSet::from([transcript(2)]));
    }

    #[test]
    fn never_deployed_path_expires_after_grace_and_republication_refreshes() {
        let mut state = State::default();
        observe(&mut state, path_info(4, &[]), 0, 100);
        assert!(state.reached(GRACE, at(101) + GRACE).keep.is_empty());

        observe(&mut state, path_info(4, &[]), 1, 500);
        assert_eq!(
            kept(&state.reached(GRACE, at(101) + GRACE)),
            BTreeSet::from([blob_of(4)])
        );
    }

    // The referencing topic drains first. The builder publishes a closure's
    // path infos before the Deploy that roots them, so a Deploy a bounded
    // replay observed was published before the path-info drain that follows it,
    // and every deploy such a replay cannot finish is one the log does not
    // describe rather than one whose records are still arriving.
    #[test]
    fn the_event_topic_drains_before_the_path_info_it_names() {
        assert_eq!(
            reduce(Index::default()).topics(),
            [Event::TOPIC, PathInfo::TOPIC]
        );
    }

    // Reversed, rotated, and every event delivered twice: state and the
    // liveness derived from it must not notice. Every path is published twice
    // with differing narinfo, so the fold has two different records per store
    // hash to converge on rather than one record repeated.
    #[test]
    fn shuffled_replay_with_redelivery_folds_to_the_same_state() {
        enum Ev {
            PathInfo(PathInfo, u64, u64),
            Deploy(EndpointId, StorePath, Hash, u64, u64),
            Attempt(EndpointId, Option<Hash>, u64, u64),
        }
        let published = |n: u8, ingest: &str| PathInfo {
            signatures: vec![format!("{ingest}:{n}")],
            ..path_info(n, &[(n + 1) % 8])
        };
        let events: Vec<Ev> = (0..8)
            .map(|n| Ev::PathInfo(published(n, "first"), u64::from(n), 100 + u64::from(n)))
            .chain((0..8).map(|n| {
                Ev::PathInfo(published(n, "second"), 8 + u64::from(n), 200 + u64::from(n))
            }))
            .chain([
                Ev::Deploy(endpoint(b'a'), path(1), sequence(1), 0, 1000),
                Ev::Deploy(endpoint(b'a'), path(3), sequence(3), 1, 2000),
                Ev::Deploy(endpoint(b'b'), path(5), sequence(5), 2, 3000),
                Ev::Attempt(endpoint(b'a'), Some(transcript(1)), 3, 1000),
                Ev::Attempt(endpoint(b'a'), Some(transcript(3)), 4, 2000),
                Ev::Attempt(endpoint(b'b'), None, 5, 3000),
            ])
            .collect();
        let apply = |state: &mut State, ev: &Ev| match ev {
            Ev::PathInfo(info, offset, ts) => {
                observe(state, info.clone(), *offset, *ts);
            }
            Ev::Deploy(endpoint, store_path, closure, offset, ts) => {
                deploy(state, *endpoint, store_path.clone(), *closure, *offset, *ts);
            }
            Ev::Attempt(endpoint, transcript, offset, ts) => {
                attempt(state, *endpoint, *transcript, *offset, *ts);
            }
        };

        let mut ordered = State::default();
        for ev in &events {
            apply(&mut ordered, ev);
        }

        let mut disordered: Vec<&Ev> = events.iter().rev().collect();
        disordered.rotate_left(4);
        disordered.extend(events.iter());
        let mut shuffled = State::default();
        for ev in disordered {
            apply(&mut shuffled, ev);
        }

        assert_eq!(ordered, shuffled);
        assert_eq!(
            ordered.reached(GRACE, at(4000)),
            shuffled.reached(GRACE, at(4000))
        );
        // And what converged is the later publication, whatever order it
        // arrived in.
        for state in [&ordered, &shuffled] {
            assert_eq!(
                state.path_info(&digest(3)).unwrap().signatures,
                ["second:3"]
            );
        }
    }
}
