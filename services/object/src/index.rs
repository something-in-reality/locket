//! The index: the path-info and event topics folded into what the service
//! knows. Every derived question is a query over this state, never a
//! transition, so any replay order converges: a narinfo, the rooted set,
//! grace, or a deploy still awaiting its facts.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, RwLock};

use anyhow::Result;
use belmont_log::{Fold, Latest, Log};
use identity::EndpointId;
use iroh_blobs::Hash;
use protocol::{Event, PathInfo, event};
use tracing::{trace, warn};

/// The folded state, shared with the cache and the follow loops.
pub type Index = Arc<RwLock<State>>;

/// This reader's name at the broker.
///
/// The fold commits no position and recovers by replay, so the name only has to
/// be its own.
const CONSUMER: &str = "object";

/// What the two topics fold to: the newest fact per store path, and every
/// deploy per host.
#[derive(Debug, Default, PartialEq)]
pub struct State {
    /// The path-info topic by store hash, newest fact per hash.
    facts: HashMap<String, Latest<Fact>>,
    /// Every Deploy per host endpoint, keyed by log offset.
    ///
    /// The newest roots, and the rest are supersession history the grace window
    /// reads.
    deploys: BTreeMap<EndpointId, BTreeMap<u64, Target>>,
}

/// One store path as the fold holds it: the fact the log carries, and the
/// blob its nar bytes live in.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fact {
    /// The narinfo fields the log carries.
    pub(crate) info: PathInfo,
    /// The blob holding the path's nar bytes, read off `info`.
    blob: Hash,
    /// Its publication time on the log (μs). A rebuild refreshes the expiry
    /// window of a never-deployed path.
    ts: u64,
}

impl Fact {
    /// Returns the fact `info` published at `ts` is, its blob address parsed.
    ///
    /// The one place a fact and its blob are tied together: a fact naming no
    /// blob names no bytes to serve, fetch or keep, and never becomes one.
    pub(crate) fn new(info: PathInfo, ts: u64) -> Result<Self> {
        let blob = Hash::from(info.blob()?);
        Ok(Fact { info, blob, ts })
    }

    /// Returns the blob holding this path's nar bytes.
    pub(crate) fn blob(&self) -> Hash {
        self.blob
    }
}

#[derive(Debug, PartialEq)]
struct Target {
    store_path: String,
    ts: u64,
}

/// What the fold says must live: the mark half of mark-and-sweep, and the
/// fetch list an object host works from.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Liveness {
    /// Store hashes reachable from the newest Deploy per host.
    pub(crate) rooted: BTreeSet<String>,
    /// Unrooted store hashes still inside the grace window, with the fact
    /// time (μs) their protection ends.
    pub(crate) grace: BTreeMap<String, u64>,
    /// Deploys naming paths whose facts have not arrived: re-resolved on every
    /// derivation as facts land, never dropped.
    ///
    /// A sweep that sees one marks what the log does name and sweeps anyway:
    /// an unresolved path names no blob, so it protects none.
    pub(crate) held: Vec<Held>,
}

/// One deploy the fold cannot yet resolve against the facts.
#[derive(Debug, PartialEq)]
pub(crate) struct Held {
    /// The host the deploy names.
    pub(crate) endpoint: EndpointId,
    /// The toplevel it names.
    pub(crate) store_path: String,
    /// The store hashes no fact has arrived for yet.
    pub(crate) missing: Vec<String>,
}

impl Liveness {
    /// Holds `hash` to `deadline`, the one merge rule for the grace map.
    ///
    /// A hash reached by several routes keeps the latest deadline any of them
    /// asks for.
    fn hold(&mut self, hash: String, deadline: u64) {
        let slot = self.grace.entry(hash).or_default();
        *slot = (*slot).max(deadline);
    }
}

impl State {
    /// Folds one path fact in, keyed by store hash: the newest wins whole.
    ///
    /// The store hash fixes the path's content but not the rest of its
    /// narinfo, because two ingests of one path can differ in the `Sig` lines
    /// the upstream cache supplied, so the fold serves what the latest ingest
    /// read rather than what the first one did.
    fn observe(&mut self, fact: Fact, offset: u64) {
        self.facts
            .entry(fact.info.store_hash.clone())
            .or_default()
            .observe(offset, fact);
    }

    /// Folds one deploy in, keyed by the endpoint it names.
    ///
    /// The offset totally orders a host's deploys on the one event topic, so
    /// insertion order cannot matter.
    fn deploy(&mut self, endpoint: EndpointId, store_path: String, offset: u64, ts: u64) {
        self.deploys
            .entry(endpoint)
            .or_default()
            .insert(offset, Target { store_path, ts });
    }

    /// Returns the fact for a store hash, as the cache renders it.
    pub(crate) fn fact(&self, store_hash: &str) -> Option<&Fact> {
        self.facts.get(store_hash).and_then(Latest::get)
    }

    /// Returns the blob a store hash's fact names, the question every reader
    /// but the cache asks of the fold.
    pub fn blob(&self, store_hash: &str) -> Option<Hash> {
        Some(self.fact(store_hash)?.blob())
    }

    /// Returns every blob a fact names: the blobs this fold is entitled to
    /// judge.
    ///
    /// A blob outside it is one the log has said nothing about, which a
    /// replay cannot tell from one whose facts have not landed yet.
    pub(crate) fn blobs(&self) -> impl Iterator<Item = Hash> {
        self.facts.values().filter_map(Latest::get).map(Fact::blob)
    }

    /// Returns the rooted set alone: what an object host must hold, whatever
    /// it keeps besides.
    ///
    /// Read at a time past every deadline with no window open, because no
    /// clock enters rooting: fact time decides it.
    pub fn rooted(&self) -> BTreeSet<String> {
        self.liveness(0, u64::MAX).rooted
    }

    /// Derives liveness: the newest Deploy per host roots its closure, the
    /// transitive closure over the references graph.
    ///
    /// A superseded closure stays in grace until `grace` (μs) after the fact
    /// time of the deploy that superseded it; a never-deployed path until
    /// `grace` after its newest publication. All comparisons are fact-time
    /// against fact-time; `now` enters only to ask "has grace elapsed", the
    /// caller's one honest clock read.
    pub(crate) fn liveness(&self, grace: u64, now: u64) -> Liveness {
        let mut live = Liveness::default();
        for (endpoint, targets) in &self.deploys {
            let mut superseded_by: Option<u64> = None;
            for target in targets.values().rev() {
                match superseded_by {
                    None => self.walk(*endpoint, &target.store_path, None, &mut live),
                    Some(ts) => {
                        let deadline = ts.saturating_add(grace);
                        if deadline > now {
                            self.walk(*endpoint, &target.store_path, Some(deadline), &mut live);
                        }
                    }
                }
                superseded_by = Some(target.ts);
            }
        }
        for (hash, fact) in self
            .facts
            .iter()
            .filter_map(|(hash, fact)| Some((hash, fact.get()?)))
        {
            let deadline = fact.ts.saturating_add(grace);
            if deadline > now {
                live.hold(hash.clone(), deadline);
            }
        }
        // Rooted wins over grace, by whichever route grace claimed it.
        for hash in &live.rooted {
            live.grace.remove(hash);
        }
        live
    }

    /// Walks one closure from `toplevel` over the references graph, into the
    /// rooted set (`deadline` none) or the grace map.
    fn walk(
        &self,
        endpoint: EndpointId,
        toplevel: &str,
        deadline: Option<u64>,
        live: &mut Liveness,
    ) {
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
            let Some(fact) = self.facts.get(&hash).and_then(Latest::get) else {
                missing.push(hash);
                continue;
            };
            for reference in &fact.info.references {
                match store_hash(reference) {
                    Some(hash) => queue.push(hash),
                    None => missing.push(reference.clone()),
                }
            }
            match deadline {
                None => {
                    live.rooted.insert(hash);
                }
                Some(deadline) => live.hold(hash, deadline),
            }
        }
        if !missing.is_empty() {
            live.held.push(Held {
                endpoint,
                store_path: toplevel.to_string(),
                missing,
            });
        }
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

/// Returns the service's one read of the log: the path facts, and the
/// deploys that root them.
fn reduce(index: Index) -> Fold<Index> {
    Fold::new(index)
        .on::<PathInfo>(|index: &mut Index, record| {
            match Fact::new(record.payload, record.timestamp) {
                Ok(fact) => index
                    .write()
                    .expect("index lock")
                    .observe(fact, record.offset),
                // A fact naming no blob names no bytes to serve, fetch or
                // keep: it is warned about and dropped, and the fold goes on
                // holding what the log does say.
                Err(e) => warn!(
                    offset = record.offset,
                    error = %format!("{e:#}"),
                    "a path fact names no blob"
                ),
            }
        })
        .on::<Event>(|index: &mut Index, record| {
            match record.payload.kind {
                Some(event::Kind::Deploy(deploy)) => match deploy.endpoint() {
                    Ok(endpoint) => index.write().expect("index lock").deploy(
                        endpoint,
                        deploy.store_path,
                        record.offset,
                        record.timestamp,
                    ),
                    // A deploy naming no endpoint roots nothing and protects
                    // nothing: the sweep goes on marking what the log does
                    // say.
                    Err(e) => warn!(
                        offset = record.offset,
                        error = %format!("{e:#}"),
                        "a deploy names no endpoint"
                    ),
                },
                Some(
                    event::Kind::Head(_)
                    | event::Kind::Build(_)
                    | event::Kind::Status(_)
                    | event::Kind::Refusal(_),
                ) => {}
                None => trace!(offset = record.offset, "an event this belmont predates"),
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
/// mid-batch.
pub(crate) async fn replay(log: &Log) -> Result<Index> {
    reduce(Index::default()).replay(log).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400_000_000;
    const GRACE: u64 = 7 * DAY;

    fn hash(n: u8) -> String {
        format!("{}{n:x}", "h".repeat(31))
    }

    fn path(n: u8) -> String {
        format!("/nix/store/{}-pkg-{n}", hash(n))
    }

    fn fact(n: u8, refs: &[u8]) -> PathInfo {
        PathInfo {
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

    // Folds one path fact in, as the reduce does.
    fn observe(state: &mut State, info: PathInfo, offset: u64, ts: u64) {
        state.observe(Fact::new(info, ts).expect("a blob address"), offset);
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

    // A fact naming no blob names no bytes to serve, fetch or keep, and never
    // becomes one the fold holds.
    #[test]
    fn fact_naming_no_blob_is_no_fact() {
        let mut state = State::default();
        let malformed = PathInfo {
            blob: b"not a blob address".to_vec(),
            ..fact(1, &[])
        };
        assert!(Fact::new(malformed, 100).is_err());
        observe(&mut state, fact(1, &[]), 0, 100);
        assert_eq!(state.blob(&hash(1)), Some(Hash::from([1; 32])));
    }

    // 1 to 2 to 3 with 4 beside them, deployed at 1. The deploy roots the whole
    // references closure and the bystander only has fact-time grace.
    #[test]
    fn newest_deploy_roots_the_references_closure() {
        let mut state = State::default();
        observe(&mut state, fact(1, &[2]), 0, 100);
        observe(&mut state, fact(2, &[3, 2]), 1, 100);
        observe(&mut state, fact(3, &[]), 2, 100);
        observe(&mut state, fact(4, &[]), 3, 100);
        state.deploy(endpoint(b'a'), path(1), 0, 200);

        let live = state.liveness(GRACE, 300);
        assert!(live.held.is_empty());
        assert_eq!(rooted(&live), vec![1, 2, 3]);
        assert_eq!(live.grace, BTreeMap::from([(hash(4), 100 + GRACE)]));
    }

    #[test]
    fn rooted_set_needs_no_clock_and_no_window() {
        let mut state = State::default();
        observe(&mut state, fact(1, &[2]), 0, 100);
        observe(&mut state, fact(2, &[]), 1, 100);
        observe(&mut state, fact(4, &[]), 2, 100);
        state.deploy(endpoint(b'a'), path(1), 0, 200);

        assert_eq!(state.rooted(), state.liveness(GRACE, 300).rooted);
        assert!(!state.rooted().contains(&hash(4)));
    }

    // The grace deadline is the superseding deploy's fact time plus the window,
    // and a path the new closure still references stays rooted.
    #[test]
    fn superseded_closure_enters_grace_and_shared_paths_stay_rooted() {
        let mut state = State::default();
        observe(&mut state, fact(1, &[2]), 0, 100);
        observe(&mut state, fact(2, &[]), 1, 100);
        observe(&mut state, fact(5, &[2]), 2, 100);
        state.deploy(endpoint(b'a'), path(1), 0, 1000);
        state.deploy(endpoint(b'a'), path(5), 1, 2000);

        let live = state.liveness(GRACE, 3000);
        assert!(live.held.is_empty());
        assert_eq!(rooted(&live), vec![2, 5]);
        assert_eq!(live.grace, BTreeMap::from([(hash(1), 2000 + GRACE)]));

        // Grace elapsed: the superseded path is released; the rooted set
        // stands.
        let live = state.liveness(GRACE, 2001 + GRACE);
        assert_eq!(rooted(&live), vec![2, 5]);
        assert!(live.grace.is_empty());

        // And with no window at all, which is every host's rule, supersession
        // releases the path the moment it is superseded.
        let live = state.liveness(0, 3000);
        assert_eq!(rooted(&live), vec![2, 5]);
        assert!(live.grace.is_empty());
    }

    #[test]
    fn held_deploy_resolves_as_facts_arrive() {
        let mut state = State::default();
        state.deploy(endpoint(b'a'), path(1), 0, 200);
        observe(&mut state, fact(1, &[2]), 0, 100);

        let live = state.liveness(GRACE, 300);
        assert_eq!(rooted(&live), vec![1]);
        assert_eq!(
            live.held,
            vec![Held {
                endpoint: endpoint(b'a'),
                store_path: path(1),
                missing: vec![hash(2)],
            }]
        );

        observe(&mut state, fact(2, &[]), 1, 250);
        let live = state.liveness(GRACE, 300);
        assert!(live.held.is_empty());
        assert_eq!(rooted(&live), vec![1, 2]);
    }

    #[test]
    fn never_deployed_fact_expires_after_grace_and_republication_refreshes() {
        let mut state = State::default();
        observe(&mut state, fact(4, &[]), 0, 100);
        assert!(state.liveness(GRACE, 101 + GRACE).grace.is_empty());

        observe(&mut state, fact(4, &[]), 1, 500);
        assert_eq!(
            state.liveness(GRACE, 101 + GRACE).grace,
            BTreeMap::from([(hash(4), 500 + GRACE)])
        );
    }

    // Reversed, rotated, and every event delivered twice: state and the
    // liveness derived from it must not notice. Every path is published twice
    // with differing narinfo, so the fold has two different facts per store
    // hash to converge on rather than one fact repeated.
    #[test]
    fn shuffled_replay_with_redelivery_folds_to_the_same_state() {
        enum Ev {
            Fact(PathInfo, u64, u64),
            Deploy(EndpointId, String, u64, u64),
        }
        let published = |n: u8, ingest: &str| PathInfo {
            signatures: vec![format!("{ingest}:{n}")],
            ..fact(n, &[(n + 1) % 8])
        };
        let events: Vec<Ev> =
            (0..8)
                .map(|n| Ev::Fact(published(n, "first"), u64::from(n), 100 + u64::from(n)))
                .chain((0..8).map(|n| {
                    Ev::Fact(published(n, "second"), 8 + u64::from(n), 200 + u64::from(n))
                }))
                .chain([
                    Ev::Deploy(endpoint(b'a'), path(1), 0, 1000),
                    Ev::Deploy(endpoint(b'a'), path(3), 1, 2000),
                    Ev::Deploy(endpoint(b'b'), path(5), 2, 3000),
                ])
                .collect();
        let apply = |state: &mut State, ev: &Ev| match ev {
            Ev::Fact(info, offset, ts) => {
                observe(state, info.clone(), *offset, *ts);
            }
            Ev::Deploy(endpoint, store_path, offset, ts) => {
                state.deploy(*endpoint, store_path.clone(), *offset, *ts);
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
            ordered.liveness(GRACE, 4000),
            shuffled.liveness(GRACE, 4000)
        );
        // And what converged is the later publication, whatever order it
        // arrived in.
        for state in [&ordered, &shuffled] {
            assert_eq!(state.fact(&hash(3)).unwrap().info.signatures, ["second:3"]);
        }
    }
}
