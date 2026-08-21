//! The index: the path-info and event topics folded into what the service
//! knows. Every derived question is a query over this state, never a
//! transition, so any replay order converges: a narinfo, the rooted set,
//! grace, or a deploy whose closure the log does not describe.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::error::{Error, Result};
use belmont_log::{Fold, Latest, Log, Published, Record};
use identity::EndpointId;
use iroh_blobs::Hash;
use protocol::{Event, event};
use tracing::{trace, warn};

/// The folded state, shared with the cache and the follow loops.
pub type Index = Arc<RwLock<State>>;

/// This reader's name at the broker.
///
/// The fold commits no position and recovers by replay, so the name only has to
/// be its own.
const CONSUMER: &str = "object";

/// What the two topics fold to: the newest path info per store path, and
/// every deploy per host.
#[derive(Debug, Default, PartialEq)]
pub struct State {
    /// The path-info topic by store hash, newest record per hash.
    path_infos: HashMap<String, Latest<PathInfo>>,
    /// Every Deploy per host endpoint, keyed by log offset.
    ///
    /// The newest roots, and the rest are supersession history the grace window
    /// reads.
    deploys: BTreeMap<EndpointId, BTreeMap<u64, Record<String>>>,
}

/// One `PathInfo` as the fold holds it: the message the log carries, the blob
/// its nar bytes live in, and the store hashes it reaches.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PathInfo {
    /// The narinfo fields the log carries.
    pub(crate) info: protocol::PathInfo,
    /// The blob holding the path's nar bytes, read off `info`.
    blob: Hash,
    /// The store hashes this path's references name, read off `info`.
    references: Vec<String>,
}

impl PathInfo {
    /// Returns `info` as the fold holds it, everything it reads of it parsed.
    ///
    /// The one place a path info and its blob are tied together: one naming no
    /// blob names no bytes to serve, fetch or keep, and never becomes one. The
    /// store hash it is filed under is held to its own store path, so it keys
    /// the fold under a hash a lookup can reach; its references are read into
    /// store hashes here because every sweep and every replicate pass walks
    /// them, and they are fixed the moment the record arrives.
    pub(crate) fn new(info: protocol::PathInfo) -> Result<Self> {
        let blob = Hash::from(info.blob()?);
        if store_hash(&info.store_path).as_deref() != Some(info.store_hash.as_str()) {
            return Err(Error::record(format!(
                "expected `{}` to be the store hash of `{}`",
                info.store_hash, info.store_path
            )));
        }
        let references = info
            .references
            .iter()
            .map(|reference| {
                store_hash(reference)
                    .ok_or_else(|| Error::record(format!("`{reference}` is no store path")))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(PathInfo {
            info,
            blob,
            references,
        })
    }

    /// Returns the blob holding this path's nar bytes.
    pub(crate) fn blob(&self) -> Hash {
        self.blob
    }
}

/// What the fold says must live: the mark half of mark-and-sweep, and the
/// fetch list an object host works from.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Liveness {
    /// Store hashes reachable from the newest Deploy per host.
    pub(crate) rooted: BTreeSet<String>,
    /// Unrooted store hashes still inside the grace window, with the
    /// publication time their protection ends.
    pub(crate) grace: BTreeMap<String, Published>,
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
    pub(crate) store_path: String,
    /// The store hashes the walk reached that the fold holds no path info for.
    ///
    /// A path info is absent three ways: no record was published for it, the
    /// fold refused the record that was, or the record does not decode as the
    /// message its topic carries, which [`Fold::on`] warns about and skips.
    pub(crate) missing: Vec<String>,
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
            self.missing.join(", ")
        )
    }
}

impl Liveness {
    /// Holds `hash` to `deadline`, the one merge rule for the grace map.
    ///
    /// A hash reached by several routes keeps the latest deadline any of them
    /// asks for.
    fn hold(&mut self, hash: String, deadline: Published) {
        self.grace
            .entry(hash)
            .and_modify(|held| *held = (*held).max(deadline))
            .or_insert(deadline);
    }
}

impl State {
    /// Folds one path info in, keyed by store hash: the newest wins whole.
    ///
    /// The store hash fixes the path's content but not the rest of its
    /// narinfo, because two ingests of one path can differ in the `Sig` lines
    /// the upstream cache supplied, so the fold serves what the latest ingest
    /// read rather than what the first one did.
    fn observe(&mut self, record: Record<PathInfo>) {
        self.path_infos
            .entry(record.payload.info.store_hash.clone())
            .or_default()
            .observe(record);
    }

    /// Folds one deploy in, keyed by the endpoint it names.
    ///
    /// The offset totally orders a host's deploys on the one event topic, so
    /// insertion order cannot matter.
    fn deploy(&mut self, endpoint: EndpointId, target: Record<String>) {
        self.deploys
            .entry(endpoint)
            .or_default()
            .insert(target.offset, target);
    }

    /// Returns the path info for a store hash, as the cache renders it.
    pub(crate) fn path_info(&self, store_hash: &str) -> Option<&PathInfo> {
        self.path_infos.get(store_hash).and_then(Latest::get)
    }

    /// Returns the blob a store hash's path info names, the question every
    /// reader but the cache asks of the fold.
    #[must_use]
    pub fn blob(&self, store_hash: &str) -> Option<Hash> {
        Some(self.path_info(store_hash)?.blob())
    }

    /// Returns every blob the fold names: the blobs it is entitled to judge.
    ///
    /// A blob outside it is one the log has said nothing about, which a
    /// replay cannot tell from one whose path info has not landed yet.
    pub(crate) fn blobs(&self) -> impl Iterator<Item = Hash> {
        self.path_infos
            .values()
            .filter_map(Latest::get)
            .map(PathInfo::blob)
    }

    /// Returns the rooted set alone: what an object host must hold, whatever
    /// it keeps besides.
    ///
    /// Read at a time past every deadline with no window open, because no
    /// clock enters rooting: publication time decides it.
    #[must_use]
    pub fn rooted(&self) -> BTreeSet<String> {
        self.reached(Duration::ZERO, Published::micros(u64::MAX))
            .rooted
    }

    /// Returns what must live once the mark reaches its fixpoint, and the
    /// rooting deploys that held it short of one otherwise.
    ///
    /// The sweep's reader. A rooting deploy the walk could not finish leaves
    /// store paths the running generation needs outside the rooted set, and a
    /// sweep on that mark deletes bytes no host can fetch back.
    pub(crate) fn liveness(&self, grace: Duration, now: Published) -> Result<Liveness, Vec<Held>> {
        let (live, rooting) = self.mark(grace, now);
        if rooting.is_empty() {
            Ok(live)
        } else {
            Err(rooting)
        }
    }

    /// Returns what the mark reached, whether or not it reached a fixpoint.
    ///
    /// The fetch list's reader. A closure the walk could not finish defers the
    /// fetches below it to the pass after its path info lands, which is the
    /// whole cost of reading a partial mark here.
    pub(crate) fn reached(&self, grace: Duration, now: Published) -> Liveness {
        self.mark(grace, now).0
    }

    /// Marks from every deploy: the newest Deploy per host roots its closure,
    /// the transitive closure over the references graph, and every rooting
    /// deploy the walk could not finish rides out beside it.
    ///
    /// A superseded closure stays in grace until `grace` after the publication
    /// time of the deploy that superseded it; a never-deployed path until
    /// `grace` after its newest publication. Every comparison is publication
    /// time against publication time; `now` enters only to ask "has grace
    /// elapsed", the caller's one honest clock read.
    fn mark(&self, grace: Duration, now: Published) -> (Liveness, Vec<Held>) {
        let mut live = Liveness::default();
        let mut rooting = Vec::new();
        for (endpoint, targets) in &self.deploys {
            let mut superseded_by: Option<Published> = None;
            for target in targets.values().rev() {
                match superseded_by {
                    None => {
                        rooting.extend(self.walk(*endpoint, &target.payload, None, &mut live));
                    }
                    Some(published) => {
                        let deadline = published + grace;
                        if deadline > now {
                            let held =
                                self.walk(*endpoint, &target.payload, Some(deadline), &mut live);
                            live.held.extend(held);
                        }
                    }
                }
                superseded_by = Some(target.published);
            }
        }
        for (hash, published) in self
            .path_infos
            .iter()
            .filter_map(|(hash, latest)| Some((hash, latest.published()?)))
        {
            let deadline = published + grace;
            if deadline > now {
                live.hold(hash.clone(), deadline);
            }
        }
        // Rooted wins over grace, by whichever route grace claimed it.
        for hash in &live.rooted {
            live.grace.remove(hash);
        }
        (live, rooting)
    }

    /// Walks one closure from `toplevel` over the references graph, into the
    /// rooted set (`deadline` none) or the grace map, and returns the deploy
    /// when the walk reached store paths the log does not describe.
    fn walk(
        &self,
        endpoint: EndpointId,
        toplevel: &str,
        deadline: Option<Published>,
        live: &mut Liveness,
    ) -> Option<Held> {
        let mut missing = Vec::new();
        let mut queue = Vec::new();
        match store_hash(toplevel) {
            Some(hash) => queue.push(hash),
            None => missing.push(toplevel.to_string()),
        }
        let mut seen = HashSet::new();
        while let Some(hash) = queue.pop() {
            if !seen.insert(hash.clone()) {
                continue;
            }
            let Some(info) = self.path_infos.get(&hash).and_then(Latest::get) else {
                missing.push(hash);
                continue;
            };
            queue.extend(info.references.iter().cloned());
            match deadline {
                None => {
                    live.rooted.insert(hash);
                }
                Some(deadline) => live.hold(hash, deadline),
            }
        }
        (!missing.is_empty()).then(|| Held {
            endpoint,
            store_path: toplevel.to_string(),
            missing,
        })
    }
}

/// Returns the 32-character store hash of a base name or full `/nix/store`
/// path.
pub(crate) fn store_hash(name: &str) -> Option<String> {
    let base = name.strip_prefix("/nix/store/").unwrap_or(name);
    match base.split_once('-') {
        Some((hash, _)) if hash.len() == 32 => Some(hash.to_string()),
        _ => None,
    }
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
            match event.kind {
                Some(event::Kind::Deploy(deploy)) => match deploy.endpoint() {
                    Ok(endpoint) => index
                        .write()
                        .expect("index lock")
                        .deploy(endpoint, Record::from_parts(envelope, deploy.store_path)),
                    // A deploy naming no endpoint roots nothing and protects
                    // nothing: the sweep goes on marking what the log does
                    // say.
                    Err(e) => warn!(
                        offset = envelope.offset,
                        error = &e as &dyn std::error::Error,
                        "a deploy names no endpoint"
                    ),
                },
                Some(
                    event::Kind::Head(_)
                    | event::Kind::Build(_)
                    | event::Kind::Status(_)
                    | event::Kind::Refusal(_),
                ) => {}
                None => trace!(offset = envelope.offset, "an event this belmont predates"),
            }
        })
        .on::<protocol::PathInfo>(|index: &mut Index, record| {
            let (envelope, info) = record.into_parts();
            match PathInfo::new(info) {
                Ok(info) => index
                    .write()
                    .expect("index lock")
                    .observe(Record::from_parts(envelope, info)),
                // A record the fold cannot read whole names no bytes to serve,
                // fetch or keep: it is warned about and dropped, and the fold
                // goes on holding what the log does say.
                Err(e) => warn!(
                    offset = envelope.offset,
                    error = &e as &dyn std::error::Error,
                    "a path info the fold cannot read"
                ),
            }
        })
}

/// Replays both topics into `index`, then keeps folding, forever.
///
/// No position is committed anywhere: a restarted fold replays and
/// re-derives.
pub(crate) async fn follow(log: &Log, index: Index) -> Result<()> {
    reduce(index)
        .follow(log, CONSUMER, None, async |_: &mut Index, _| Ok(()))
        .await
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

    fn hash(n: u8) -> String {
        format!("{}{n:x}", "h".repeat(31))
    }

    fn path(n: u8) -> String {
        format!("/nix/store/{}-pkg-{n}", hash(n))
    }

    fn path_info(n: u8, refs: &[u8]) -> protocol::PathInfo {
        protocol::PathInfo {
            store_path: path(n),
            store_hash: hash(n),
            nar_hash: format!("sha256-{n}"),
            nar_size: u64::from(n) * 100,
            references: refs
                .iter()
                .map(|m| format!("{}-pkg-{m}", hash(*m)))
                .collect(),
            signatures: vec![format!("cluster:{n}")],
            ca: None,
            blob: vec![n; 32],
        }
    }

    // Folds one path info in, as the reduce does.
    fn observe(state: &mut State, info: protocol::PathInfo, offset: u64, ts: u64) {
        state.observe(Record {
            offset,
            published: Published::micros(ts),
            payload: PathInfo::new(info).expect("a blob address"),
        });
    }

    // Folds one deploy in, as the reduce does.
    fn deploy(state: &mut State, endpoint: EndpointId, store_path: String, offset: u64, ts: u64) {
        state.deploy(
            endpoint,
            Record {
                offset,
                published: Published::micros(ts),
                payload: store_path,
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

    fn rooted(live: &Liveness) -> Vec<u8> {
        live.rooted
            .iter()
            .map(|h| u8::from_str_radix(&h[31..], 16).unwrap())
            .collect()
    }

    // A path info the fold cannot read whole names no bytes to serve, fetch or
    // keep, and never becomes one the fold holds: no blob address, a store hash
    // that is not its own path's, or a reference naming no store path. The last
    // two are what let liveness walk parsed hashes rather than re-read them, and
    // what keeps the fold from filing an entry under a key no lookup reaches.
    #[test]
    fn path_info_the_fold_cannot_read_is_refused() {
        let mut state = State::default();
        for malformed in [
            protocol::PathInfo {
                blob: b"not a blob address".to_vec(),
                ..path_info(1, &[])
            },
            protocol::PathInfo {
                store_hash: "short".into(),
                ..path_info(1, &[])
            },
            protocol::PathInfo {
                references: vec!["not a store path".into()],
                ..path_info(1, &[])
            },
        ] {
            assert!(PathInfo::new(malformed).is_err());
        }
        observe(&mut state, path_info(1, &[]), 0, 100);
        assert_eq!(state.blob(&hash(1)), Some(Hash::from([1; 32])));
    }

    // 1 to 2 to 3 with 4 beside them, deployed at 1. The deploy roots the whole
    // references closure and the bystander only has publication-time grace.
    #[test]
    fn newest_deploy_roots_the_references_closure() {
        let mut state = State::default();
        observe(&mut state, path_info(1, &[2]), 0, 100);
        observe(&mut state, path_info(2, &[3, 2]), 1, 100);
        observe(&mut state, path_info(3, &[]), 2, 100);
        observe(&mut state, path_info(4, &[]), 3, 100);
        deploy(&mut state, endpoint(b'a'), path(1), 0, 200);

        let live = state
            .liveness(GRACE, at(300))
            .expect("every closure walked");
        assert!(live.held.is_empty());
        assert_eq!(rooted(&live), vec![1, 2, 3]);
        assert_eq!(live.grace, BTreeMap::from([(hash(4), at(100) + GRACE)]));
    }

    #[test]
    fn rooted_set_needs_no_clock_and_no_window() {
        let mut state = State::default();
        observe(&mut state, path_info(1, &[2]), 0, 100);
        observe(&mut state, path_info(2, &[]), 1, 100);
        observe(&mut state, path_info(4, &[]), 2, 100);
        deploy(&mut state, endpoint(b'a'), path(1), 0, 200);

        assert_eq!(state.rooted(), state.reached(GRACE, at(300)).rooted);
        assert!(!state.rooted().contains(&hash(4)));
    }

    // The grace deadline is the superseding deploy's publication time plus the
    // window, and a path the new closure still references stays rooted.
    #[test]
    fn superseded_closure_enters_grace_and_shared_paths_stay_rooted() {
        let mut state = State::default();
        observe(&mut state, path_info(1, &[2]), 0, 100);
        observe(&mut state, path_info(2, &[]), 1, 100);
        observe(&mut state, path_info(5, &[2]), 2, 100);
        deploy(&mut state, endpoint(b'a'), path(1), 0, 1000);
        deploy(&mut state, endpoint(b'a'), path(5), 1, 2000);

        let live = state
            .liveness(GRACE, at(3000))
            .expect("every closure walked");
        assert!(live.held.is_empty());
        assert_eq!(rooted(&live), vec![2, 5]);
        assert_eq!(live.grace, BTreeMap::from([(hash(1), at(2000) + GRACE)]));

        // Grace elapsed: the superseded path is released; the rooted set
        // stands.
        let live = state.reached(GRACE, at(2001) + GRACE);
        assert_eq!(rooted(&live), vec![2, 5]);
        assert!(live.grace.is_empty());

        // And with no window at all, which is every host's rule, supersession
        // releases the path the moment it is superseded.
        let live = state.reached(Duration::ZERO, at(3000));
        assert_eq!(rooted(&live), vec![2, 5]);
        assert!(live.grace.is_empty());
    }

    // A toplevel whose record the fold refuses strands the closure below it:
    // the walk cannot traverse a path info the fold never held, so the
    // referenced path never enters the rooted set. The mark is short of its
    // fixpoint, and the sweep's reader refuses it while the fetch list's reader
    // takes what it reached.
    #[test]
    fn a_rooting_deploy_the_walk_cannot_finish_refuses_the_mark() {
        let mut state = State::default();
        // The referenced path is well formed and folded; its toplevel is not.
        observe(&mut state, path_info(2, &[]), 0, 100);
        deploy(&mut state, endpoint(b'a'), path(1), 0, 200);

        assert_eq!(
            state.liveness(Duration::ZERO, at(300)),
            Err(vec![Held {
                endpoint: endpoint(b'a'),
                store_path: path(1),
                missing: vec![hash(1)],
            }])
        );
        let live = state.reached(Duration::ZERO, at(300));
        assert!(live.rooted.is_empty(), "the referenced path is unrooted");
        assert!(live.grace.is_empty(), "and no window stands behind it");

        // The toplevel's record lands, and the mark reaches its fixpoint.
        observe(&mut state, path_info(1, &[2]), 1, 250);
        let live = state
            .liveness(Duration::ZERO, at(300))
            .expect("every closure walked");
        assert_eq!(rooted(&live), vec![1, 2]);
    }

    // The other class: no running generation names a superseded closure, so a
    // walk that cannot finish one costs the grace window on the store paths it
    // never reached and nothing else.
    #[test]
    fn a_superseded_deploy_the_walk_cannot_finish_costs_only_its_window() {
        let mut state = State::default();
        observe(&mut state, path_info(5, &[]), 0, 100);
        deploy(&mut state, endpoint(b'a'), path(1), 0, 1000);
        deploy(&mut state, endpoint(b'a'), path(5), 1, 2000);

        let live = state
            .liveness(GRACE, at(3000))
            .expect("the rooting deploy walked whole");
        assert_eq!(rooted(&live), vec![5]);
        assert_eq!(
            live.held,
            vec![Held {
                endpoint: endpoint(b'a'),
                store_path: path(1),
                missing: vec![hash(1)],
            }]
        );
    }

    #[test]
    fn never_deployed_path_expires_after_grace_and_republication_refreshes() {
        let mut state = State::default();
        observe(&mut state, path_info(4, &[]), 0, 100);
        assert!(state.reached(GRACE, at(101) + GRACE).grace.is_empty());

        observe(&mut state, path_info(4, &[]), 1, 500);
        assert_eq!(
            state.reached(GRACE, at(101) + GRACE).grace,
            BTreeMap::from([(hash(4), at(500) + GRACE)])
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
            [Event::TOPIC, protocol::PathInfo::TOPIC]
        );
    }

    // Reversed, rotated, and every event delivered twice: state and the
    // liveness derived from it must not notice. Every path is published twice
    // with differing narinfo, so the fold has two different records per store
    // hash to converge on rather than one record repeated.
    #[test]
    fn shuffled_replay_with_redelivery_folds_to_the_same_state() {
        enum Ev {
            PathInfo(protocol::PathInfo, u64, u64),
            Deploy(EndpointId, String, u64, u64),
        }
        let published = |n: u8, ingest: &str| protocol::PathInfo {
            signatures: vec![format!("{ingest}:{n}")],
            ..path_info(n, &[(n + 1) % 8])
        };
        let events: Vec<Ev> = (0..8)
            .map(|n| Ev::PathInfo(published(n, "first"), u64::from(n), 100 + u64::from(n)))
            .chain((0..8).map(|n| {
                Ev::PathInfo(published(n, "second"), 8 + u64::from(n), 200 + u64::from(n))
            }))
            .chain([
                Ev::Deploy(endpoint(b'a'), path(1), 0, 1000),
                Ev::Deploy(endpoint(b'a'), path(3), 1, 2000),
                Ev::Deploy(endpoint(b'b'), path(5), 2, 3000),
            ])
            .collect();
        let apply = |state: &mut State, ev: &Ev| match ev {
            Ev::PathInfo(info, offset, ts) => {
                observe(state, info.clone(), *offset, *ts);
            }
            Ev::Deploy(endpoint, store_path, offset, ts) => {
                deploy(state, *endpoint, store_path.clone(), *offset, *ts);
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
                state.path_info(&hash(3)).unwrap().info.signatures,
                ["second:3"]
            );
        }
    }
}
