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
    path_infos: HashMap<Digest, Latest<PathInfo>>,
    /// Every Deploy per host endpoint, keyed by log offset.
    ///
    /// The newest roots, and the rest are supersession history the grace window
    /// reads.
    deploys: BTreeMap<EndpointId, BTreeMap<u64, Record<StorePath>>>,
}

/// What the fold says must live: the mark half of mark-and-sweep, and the
/// fetch list an object host works from.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Liveness {
    /// Store hashes reachable from the newest Deploy per host.
    pub(crate) rooted: BTreeSet<Digest>,
    /// Unrooted store hashes still inside the grace window, with the
    /// publication time their protection ends.
    pub(crate) grace: BTreeMap<Digest, Published>,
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

impl Liveness {
    /// Holds `hash` to `deadline`, the one merge rule for the grace map.
    ///
    /// A hash reached by several routes keeps the latest deadline any of them
    /// asks for.
    fn hold(&mut self, hash: Digest, deadline: Published) {
        self.grace
            .entry(hash)
            .and_modify(|held| *held = (*held).max(deadline))
            .or_insert(deadline);
    }
}

impl State {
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

    /// Folds one deploy in, keyed by the endpoint it names.
    ///
    /// The offset totally orders a host's deploys on the one event topic, so
    /// insertion order cannot matter.
    fn deploy(&mut self, endpoint: EndpointId, target: Record<StorePath>) {
        self.deploys
            .entry(endpoint)
            .or_default()
            .insert(target.offset, target);
    }

    /// Returns the path info for a store hash, as the cache renders it.
    pub(crate) fn path_info(&self, store_hash: &Digest) -> Option<&PathInfo> {
        self.path_infos.get(store_hash).and_then(Latest::get)
    }

    /// Returns the blob a store hash's path info names, the question every
    /// reader but the cache asks of the fold.
    #[must_use]
    pub fn blob(&self, store_hash: &Digest) -> Option<Hash> {
        Some(blob(self.path_info(store_hash)?))
    }

    /// Returns every blob the fold names: the blobs it is entitled to judge.
    ///
    /// A blob outside it is one the log has said nothing about, which a
    /// replay cannot tell from one whose path info has not landed yet.
    pub(crate) fn blobs(&self) -> impl Iterator<Item = Hash> {
        self.path_infos.values().filter_map(Latest::get).map(blob)
    }

    /// Returns the rooted set alone: what an object host must hold, whatever
    /// it keeps besides.
    ///
    /// Read at a time past every deadline with no window open, because no
    /// clock enters rooting: publication time decides it.
    #[must_use]
    pub fn rooted(&self) -> BTreeSet<Digest> {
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
                live.hold(*hash, deadline);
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
        toplevel: &StorePath,
        deadline: Option<Published>,
        live: &mut Liveness,
    ) -> Option<Held> {
        let mut missing = Vec::new();
        let mut queue = vec![*toplevel.digest()];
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
            match deadline {
                None => {
                    live.rooted.insert(hash);
                }
                Some(deadline) => live.hold(hash, deadline),
            }
        }
        (!missing.is_empty()).then(|| Held {
            endpoint,
            store_path: toplevel.clone(),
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
            match event {
                Event::Deploy(deploy) => index.write().expect("index lock").deploy(
                    deploy.endpoint,
                    Record::from_parts(envelope, deploy.store_path),
                ),
                Event::Head(_) | Event::Build(_) | Event::Status(_) | Event::Refusal(_) => {}
            }
        })
        .on::<PathInfo>(|index: &mut Index, record| {
            index.write().expect("index lock").observe(record);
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

    // Folds one deploy in, as the reduce does.
    fn deploy(
        state: &mut State,
        endpoint: EndpointId,
        store_path: StorePath,
        offset: u64,
        ts: u64,
    ) {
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
            .map(|h| {
                let text = h.to_string();
                u8::from_str_radix(&text[31..], 16).unwrap()
            })
            .collect()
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
        assert_eq!(live.grace, BTreeMap::from([(digest(4), at(100) + GRACE)]));
    }

    #[test]
    fn rooted_set_needs_no_clock_and_no_window() {
        let mut state = State::default();
        observe(&mut state, path_info(1, &[2]), 0, 100);
        observe(&mut state, path_info(2, &[]), 1, 100);
        observe(&mut state, path_info(4, &[]), 2, 100);
        deploy(&mut state, endpoint(b'a'), path(1), 0, 200);

        assert_eq!(state.rooted(), state.reached(GRACE, at(300)).rooted);
        assert!(!state.rooted().contains(&digest(4)));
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
        assert_eq!(live.grace, BTreeMap::from([(digest(1), at(2000) + GRACE)]));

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
                missing: vec![digest(1)],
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
                missing: vec![digest(1)],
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
            BTreeMap::from([(digest(4), at(500) + GRACE)])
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
            Deploy(EndpointId, StorePath, u64, u64),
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
                state.path_info(&digest(3)).unwrap().signatures,
                ["second:3"]
            );
        }
    }
}
