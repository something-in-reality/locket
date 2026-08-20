//! The index: the path-info and event topics folded into what the service
//! knows. Every derived question — a narinfo, the rooted set, grace, a deploy
//! still awaiting its facts — is a query over this state, never a transition,
//! so any replay order converges.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::str::FromStr;
use std::sync::{Arc, RwLock};

use anyhow::{Result, anyhow, bail};
use belmont_log::{Fold, Latest, Log};
use identity::EndpointId;
use iroh_blobs::Hash;
use protocol::{Event, PathInfo, event};
use tracing::{trace, warn};

/// The folded state, shared with the cache and the follow loops.
pub type Index = Arc<RwLock<State>>;

/// This reader's name at the broker. The fold commits no position — its
/// recovery is the replay — so the name only has to be its own.
const CONSUMER: &str = "object";

/// What the two topics fold to: the newest fact per store path, and every
/// deploy per host.
#[derive(Debug, Default, PartialEq)]
pub struct State {
    /// The path-info topic by store hash, newest fact per hash.
    facts: HashMap<String, Latest<Fact>>,
    /// Every Deploy per host endpoint, keyed by log offset — the newest
    /// roots, the rest are supersession history the grace window reads.
    deploys: BTreeMap<EndpointId, BTreeMap<u64, Target>>,
}

#[derive(Debug, PartialEq)]
struct Fact {
    info: PathInfo,
    /// Its publication time on the log (μs) — a rebuild refreshes the expiry
    /// window of a never-deployed path.
    ts: u64,
}

#[derive(Debug, PartialEq)]
struct Target {
    system: String,
    ts: u64,
}

/// What the fold says must live: the mark half of mark-and-sweep, and the
/// fetch list an object host works from.
#[derive(Debug, Default, PartialEq)]
pub struct Liveness {
    /// Store hashes reachable from the newest Deploy per host.
    pub rooted: BTreeSet<String>,
    /// Unrooted store hashes still inside the grace window, with the fact
    /// time (μs) their protection ends.
    pub grace: BTreeMap<String, u64>,
    /// Deploys naming paths whose facts have not arrived: re-resolved on
    /// every derivation as facts land, never dropped. A sweep that sees one
    /// aborts — the rooted set is not fully known.
    pub held: Vec<Held>,
}

/// One deploy the fold cannot yet resolve against the facts.
#[derive(Debug, PartialEq)]
pub struct Held {
    /// The host the deploy names.
    pub endpoint: EndpointId,
    /// The toplevel it names.
    pub system: String,
    /// The store hashes no fact has arrived for yet.
    pub missing: Vec<String>,
}

impl Liveness {
    /// Holds `hash` to `deadline` — the one merge rule for the grace map: a
    /// hash reached by several routes keeps the latest deadline any of them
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
    /// narinfo — two ingests of one path can differ in the `Sig` lines the
    /// upstream cache supplied — so the fold serves what the latest ingest
    /// read rather than what the first one did.
    fn fact(&mut self, info: PathInfo, offset: u64, ts: u64) {
        self.facts
            .entry(info.store_hash.clone())
            .or_default()
            .observe(offset, Fact { info, ts });
    }

    /// Folds one deploy in, keyed by the endpoint it names.
    ///
    /// The offset totally orders a host's deploys on the one event topic, so
    /// insertion order cannot matter.
    fn deploy(&mut self, endpoint: EndpointId, system: String, offset: u64, ts: u64) {
        self.deploys
            .entry(endpoint)
            .or_default()
            .insert(offset, Target { system, ts });
    }

    /// Returns the fact for a store hash, as the cache and ingest read it.
    pub fn info(&self, store_hash: &str) -> Option<&PathInfo> {
        self.facts
            .get(store_hash)
            .and_then(Latest::get)
            .map(|fact| &fact.info)
    }

    /// Returns every blob a fact names — the blobs this fold is entitled to
    /// judge.
    ///
    /// A blob outside it is one the log has said nothing about, which a
    /// replay cannot tell from one whose facts have not landed yet.
    pub fn blobs(&self) -> impl Iterator<Item = &str> {
        self.facts
            .values()
            .filter_map(Latest::get)
            .map(|fact| fact.info.blob_hash.as_str())
    }

    /// Returns the rooted set alone: what an object host must hold, whatever
    /// it keeps besides.
    ///
    /// Read at a time past every deadline with no window open, because no
    /// clock enters rooting — fact time decides it.
    pub fn rooted(&self) -> BTreeSet<String> {
        self.liveness(0, u64::MAX).rooted
    }

    /// Derives liveness: the newest Deploy per host roots its closure — the
    /// transitive closure over the references graph.
    ///
    /// A superseded closure stays in grace until `grace` (μs) after the fact
    /// time of the deploy that superseded it; a never-deployed path until
    /// `grace` after its newest publication. All comparisons are fact-time
    /// against fact-time; `now` enters only to ask "has grace elapsed" — the
    /// caller's one honest clock read.
    pub fn liveness(&self, grace: u64, now: u64) -> Liveness {
        let mut live = Liveness::default();
        for (endpoint, targets) in &self.deploys {
            let mut superseded_by: Option<u64> = None;
            for target in targets.values().rev() {
                match superseded_by {
                    None => self.walk(*endpoint, &target.system, None, &mut live),
                    Some(ts) => {
                        let deadline = ts.saturating_add(grace);
                        if deadline > now {
                            self.walk(*endpoint, &target.system, Some(deadline), &mut live);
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
                system: toplevel.to_string(),
                missing,
            });
        }
    }
}

/// Returns the 32-character store hash of a base name or full `/nix/store`
/// path.
pub fn store_hash(name: &str) -> Option<String> {
    let base = name.strip_prefix("/nix/store/").unwrap_or(name);
    match base.split_once('-') {
        Some((hash, _)) if hash.len() == 32 => Some(hash.to_string()),
        _ => None,
    }
}

/// Returns the blob a fact's ref names — the one reading of `blob_hash`,
/// which is a bare string off the wire.
///
/// `Hash::from_str` decodes into a fixed 32-byte buffer and its decoder
/// *panics* rather than erring when the input cannot fill it, so the two
/// lengths that can are checked first: 64 hex characters, which is what
/// `Hash` renders itself as, or 52 base32.
pub fn blob_ref(blob_hash: &str) -> Result<Hash> {
    if !matches!(blob_hash.len(), 52 | 64) {
        bail!(
            "expected a blob ref of 64 hex or 52 base32 characters, found {} in `{blob_hash}`",
            blob_hash.len()
        );
    }
    Hash::from_str(blob_hash).map_err(|e| anyhow!("blob ref `{blob_hash}`: {e}"))
}

/// Returns the service's one read of the log: the path facts, and the
/// deploys that root them.
fn reduce(index: Index) -> Fold<Index> {
    Fold::new(index)
        .on::<PathInfo>(|index: &mut Index, record| {
            index.write().expect("index lock").fact(
                record.payload,
                record.offset,
                record.timestamp,
            );
        })
        .on::<Event>(|index: &mut Index, record| {
            match record.payload.kind {
                Some(event::Kind::Deploy(deploy)) => match deploy.endpoint() {
                    Ok(endpoint) => index.write().expect("index lock").deploy(
                        endpoint,
                        deploy.system,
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

/// Returns a bounded replay into an index of its own — the read GC marks
/// against, so a sweep never judges a live fold caught mid-batch.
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
            blob_hash: format!("{n:064x}"),
        }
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

    /// A blob ref is a bare string a publisher chose, and the decoder behind
    /// `Hash::from_str` panics on a length it cannot fill: every reading of
    /// one goes through the guard, which returns an error the caller can
    /// skip and log.
    #[test]
    fn a_blob_ref_of_any_length_is_an_error_and_never_a_panic() {
        let blob = Hash::new(b"nar bytes");
        assert_eq!(blob_ref(&blob.to_string()).unwrap(), blob);
        for wrong in ["", "not a blob ref", &"f".repeat(63), &"f".repeat(65)] {
            let err = format!("{:#}", blob_ref(wrong).unwrap_err());
            assert!(err.contains("blob ref"), "{err}");
        }
        // The right length and the wrong alphabet is the decoder's own error.
        assert!(blob_ref(&"z".repeat(64)).is_err());
    }

    /// 1 → 2 → 3 with 4 beside them, deployed at 1: the deploy roots the
    /// whole references closure; the bystander only has fact-time grace.
    #[test]
    fn the_newest_deploy_roots_the_references_closure() {
        let mut state = State::default();
        state.fact(fact(1, &[2]), 0, 100);
        state.fact(fact(2, &[3, 2]), 1, 100);
        state.fact(fact(3, &[]), 2, 100);
        state.fact(fact(4, &[]), 3, 100);
        state.deploy(endpoint(b'a'), path(1), 0, 200);

        let live = state.liveness(GRACE, 300);
        assert!(live.held.is_empty());
        assert_eq!(rooted(&live), vec![1, 2, 3]);
        assert_eq!(live.grace, BTreeMap::from([(hash(4), 100 + GRACE)]));
    }

    /// Rootedness is the rule, so it reads without a clock and without a
    /// window: the same set the grace read roots, and nothing else.
    #[test]
    fn the_rooted_set_needs_no_clock_and_no_window() {
        let mut state = State::default();
        state.fact(fact(1, &[2]), 0, 100);
        state.fact(fact(2, &[]), 1, 100);
        state.fact(fact(4, &[]), 2, 100);
        state.deploy(endpoint(b'a'), path(1), 0, 200);

        assert_eq!(state.rooted(), state.liveness(GRACE, 300).rooted);
        assert!(!state.rooted().contains(&hash(4)));
    }

    /// Supersession unroots into grace — the deadline is the superseding
    /// deploy's fact time plus the window — and a path the new closure still
    /// references stays rooted.
    #[test]
    fn a_superseded_closure_enters_grace_and_shared_paths_stay_rooted() {
        let mut state = State::default();
        state.fact(fact(1, &[2]), 0, 100);
        state.fact(fact(2, &[]), 1, 100);
        state.fact(fact(5, &[2]), 2, 100);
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

        // And with no window at all — every host's rule — supersession
        // releases the path the moment it is superseded.
        let live = state.liveness(0, 3000);
        assert_eq!(rooted(&live), vec![2, 5]);
        assert!(live.grace.is_empty());
    }

    /// A deploy whose facts haven't arrived is held — never dropped — and
    /// resolves by itself once the facts land.
    #[test]
    fn a_held_deploy_resolves_as_facts_arrive() {
        let mut state = State::default();
        state.deploy(endpoint(b'a'), path(1), 0, 200);
        state.fact(fact(1, &[2]), 0, 100);

        let live = state.liveness(GRACE, 300);
        assert_eq!(rooted(&live), vec![1]);
        assert_eq!(
            live.held,
            vec![Held {
                endpoint: endpoint(b'a'),
                system: path(1),
                missing: vec![hash(2)],
            }]
        );

        state.fact(fact(2, &[]), 1, 250);
        let live = state.liveness(GRACE, 300);
        assert!(live.held.is_empty());
        assert_eq!(rooted(&live), vec![1, 2]);
    }

    /// A never-deployed fact expires `grace` after its newest publication;
    /// re-publication refreshes the window.
    #[test]
    fn a_never_deployed_fact_expires_after_grace_and_republication_refreshes() {
        let mut state = State::default();
        state.fact(fact(4, &[]), 0, 100);
        assert!(state.liveness(GRACE, 101 + GRACE).grace.is_empty());

        state.fact(fact(4, &[]), 1, 500);
        assert_eq!(
            state.liveness(GRACE, 101 + GRACE).grace,
            BTreeMap::from([(hash(4), 500 + GRACE)])
        );
    }

    /// Reversed, rotated, and every event delivered twice: state and the
    /// liveness derived from it must not notice. Every path is published
    /// twice with differing narinfo, so the fold has two different facts per
    /// store hash to converge on rather than one fact repeated.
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
            Ev::Fact(info, offset, ts) => state.fact(info.clone(), *offset, *ts),
            Ev::Deploy(endpoint, system, offset, ts) => {
                state.deploy(*endpoint, system.clone(), *offset, *ts);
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
            assert_eq!(state.info(&hash(3)).unwrap().signatures, ["second:3"]);
        }
    }
}
