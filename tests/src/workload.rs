//! A workload over a simulation: [`Workload`] draws from the seed the changes a person makes to
//! the canonical locket, one at a time, each valid by the files' rules, for a test to deploy
//! under the schedule of faults; then it repairs what it broke, so that the healed locket can
//! converge.

use std::collections::BTreeSet;

use manifest::{Locket, Role};
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use schema::Name;
use schema::test::{CLOUD, GUEST, HOSTNAME, SITE};

use crate::{Builder, Exit, PLAIN, Reached, Refusal, Shown, Sim, app, locket};

/// The app a workload adds beside the canonical locket's `site`, the flake input of its name.
const PROVER: Name = Name::from_static("prover");

/// The flake of [`PROVER`], which builds the guest `prover`.
const PROVER_FLAKE: &str = "github:test/prover";

/// The hosts whose roles a workload changes, and which it loses: the canonical locket's Linux
/// hosts. The Mac, `laptop`, is the only builder of its platform, and the machine the command
/// runs on. An app runs on any host.
const LINUX: [Name; 2] = [CLOUD, GUEST];

/// A kind of change that a workload draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    /// A module of a host changed, so the host's system changed.
    System,
    /// An app was added on some hosts.
    AppAdded,
    /// An app moved to other hosts.
    AppMoved,
    /// An app was removed.
    AppRemoved,
    /// A Linux host gained or lost the role `builder` or `edge` while another Linux host keeps
    /// it: a component of the release was placed on other hosts.
    Placed,
    /// A Linux host whose store is a prefix of the primary's became a replica.
    Replicated,
    /// A Linux host whose store may hold events the primary lacks became a replica. It does not
    /// follow where it holds another history, and is a replica until the next change, which a
    /// person makes after removing the role.
    Rejoined,
    /// The replica stopped being one.
    Unreplicated,
    /// The replica was declared the primary, and the primary became a host with neither role.
    Promoted,
    /// A host's system changed to one whose build fails.
    BuildFailed,
    /// A host's system changed, and its activations fail until the next change.
    ActivationFailed,
    /// A Linux host lost its disk and was installed again. A lost primary's replica, if it has
    /// one, is declared the primary in its place.
    Lost,
}

impl Change {
    /// Every kind of change.
    pub const ALL: [Change; 12] = [
        Change::System,
        Change::AppAdded,
        Change::AppMoved,
        Change::AppRemoved,
        Change::Placed,
        Change::Replicated,
        Change::Rejoined,
        Change::Unreplicated,
        Change::Promoted,
        Change::BuildFailed,
        Change::ActivationFailed,
        Change::Lost,
    ];
}

/// What a workload knows of the database's hosts beyond the files.
#[derive(Debug, Clone, Default)]
struct Stores {
    /// The hosts whose database stores events: the primary, and each host that followed it.
    stored: BTreeSet<Name>,
    /// The hosts whose store may hold events the primary lacks, which therefore do not follow it
    /// until they are lost.
    diverged: BTreeSet<Name>,
    /// The hosts of [`Stores::diverged`] that the last change made a replica.
    rejoined: BTreeSet<Name>,
    /// The replicas of the running declaration as the change is drawn: a promotion declares one
    /// of them the primary, since the command refuses any other host.
    running: Vec<Name>,
}

/// Draws from the seed the changes a person makes to the canonical locket, one at a time:
/// [`Change`]. Each change is valid by the files' rules: one primary, a builder for each platform,
/// an edge, and at most one replica. A change the files refuse anyway is undone and counted
/// ([`Workload::deployed`]). A failed build or activation, and a replica whose store may hold
/// another history, lasts until the next change, which a person makes after repairing it.
///
/// It writes a `note:` for each change and each deploy's end, which a failing test shows.
#[derive(Debug)]
pub struct Workload {
    random: StdRng,
    stores: Stores,
    /// The hosts whose declared system fails to build.
    unbuilt: BTreeSet<Name>,
    /// The hosts whose activations fail.
    failing: BTreeSet<Name>,
    /// The locket's file and the stores before the last change, which a refusal restores.
    before: Option<(Locket, Stores)>,
}

impl Workload {
    /// The states a workload's test counts: each kind of change drawn, and each way its deploys
    /// ended other than converged.
    pub const REACHED: [Reached; 17] = [
        Reached::Drawn(Change::System),
        Reached::Drawn(Change::AppAdded),
        Reached::Drawn(Change::AppMoved),
        Reached::Drawn(Change::AppRemoved),
        Reached::Drawn(Change::Placed),
        Reached::Drawn(Change::Replicated),
        Reached::Drawn(Change::Rejoined),
        Reached::Drawn(Change::Unreplicated),
        Reached::Drawn(Change::Promoted),
        Reached::Drawn(Change::BuildFailed),
        Reached::Drawn(Change::ActivationFailed),
        Reached::Drawn(Change::Lost),
        Reached::Invalid,
        Reached::Refused,
        Reached::Failed,
        Reached::Unfinished,
        Reached::Interrupted,
    ];

    /// Returns the builder of the canonical locket with the flake of each app a workload adds.
    pub fn builder() -> Builder {
        Sim::builder(locket()).app(PROVER_FLAKE, "prover", PLAIN)
    }

    /// Creates the workload of `sim`, a simulation of [`Workload::builder`], drawn from its
    /// seed.
    #[must_use]
    pub fn new(sim: &Sim) -> Workload {
        Workload {
            random: StdRng::seed_from_u64(sim.seed() ^ 0x776f_726b_6c6f_6164),
            stores: Stores {
                stored: BTreeSet::from([primary(&sim.nix().locket())]),
                ..Stores::default()
            },
            unbuilt: BTreeSet::new(),
            failing: BTreeSet::new(),
            before: None,
        }
    }

    /// Repairs what the previous change broke ([`Workload::heal`]), then draws a change, applies
    /// it to `sim`'s files, nix, or a machine, and counts it. Returns its kind.
    pub async fn change(&mut self, sim: &Sim) -> Change {
        self.heal(sim);
        let locket = sim.nix().locket();
        self.stores.running = sim.declaration().replicas;
        self.before = Some((locket.clone(), self.stores.clone()));
        let possible: Vec<Change> = (Change::ALL.into_iter())
            .filter(|change| self.possible(&locket, *change))
            .collect();
        let change = possible[self.random.random_range(0..possible.len())];
        self.apply(sim, locket, change).await;
        sim.reach(Reached::Drawn(change));
        let configured = sim.nix().locket();
        let roles = (configured.hosts.iter()).map(|(host, declared)| (host, &declared.roles));
        let apps = (configured.apps.iter()).map(|(app, declared)| (app, &declared.hosts));
        eprintln!(
            "note: drew {change:?} at {:?}; roles {:?}; apps {:?}",
            sim.now(),
            roles.collect::<Vec<_>>(),
            apps.collect::<Vec<_>>()
        );
        change
    }

    /// Counts how the deploy of the last change ended, `None` if it was interrupted. Where the
    /// files produced no declaration, undoes the change to the locket's file.
    pub fn deployed(&mut self, sim: &Sim, deployed: Option<Shown>) {
        if let Some(shown) = &deployed {
            let lines = shown
                .text
                .lines()
                .filter(|line| !line.starts_with(['=', ' ']));
            let lines: Vec<&str> = lines.collect();
            eprintln!("note: deploy ended {:?}: {lines:?}", shown.exit);
        }
        let ended = deployed.map(|shown| shown.exit);
        let reached = match ended {
            None => Reached::Interrupted,
            Some(Ok(Exit::Converged)) => return,
            Some(Ok(Exit::Unfinished)) => Reached::Unfinished,
            Some(Ok(_)) => Reached::Failed,
            Some(Err(Refusal::Manifest(_))) => {
                if let Some((locket, stores)) = self.before.take() {
                    sim.configure(|configured| *configured = locket);
                    self.stores = stores;
                }
                Reached::Invalid
            }
            Some(Err(_)) => Reached::Refused,
        };
        sim.reach(reached);
    }

    /// Repairs what the last change broke, as a person does: activations succeed again, each
    /// host whose system fails to build changes to one that builds, and a replica whose store
    /// may hold another history is one no longer.
    pub fn heal(&mut self, sim: &Sim) {
        for host in std::mem::take(&mut self.stores.rejoined) {
            sim.configure(|locket| role(locket, &host, Role::Replica, false));
        }
        for host in std::mem::take(&mut self.failing) {
            sim.host(&host).machine().succeed();
        }
        for host in std::mem::take(&mut self.unbuilt) {
            sim.change(&host);
        }
    }

    /// Returns whether `change` has a host or an app to apply to in `locket`.
    fn possible(&self, locket: &Locket, change: Change) -> bool {
        match change {
            Change::System | Change::BuildFailed | Change::ActivationFailed | Change::Lost => true,
            Change::AppAdded => Workload::apps().any(|app| !locket.apps.contains_key(&app)),
            Change::AppMoved | Change::AppRemoved => !locket.apps.is_empty(),
            Change::Placed => !Workload::placements(locket).is_empty(),
            Change::Replicated => self.followers(locket, false).next().is_some(),
            Change::Rejoined => self.followers(locket, true).next().is_some(),
            Change::Unreplicated => replica(locket).is_some(),
            Change::Promoted => self.promotable(locket).is_some(),
        }
    }

    /// Applies `change` to `sim`, whose locket's file is `locket`.
    async fn apply(&mut self, sim: &Sim, mut locket: Locket, change: Change) {
        let hosts: Vec<Name> = locket.hosts.keys().cloned().collect();
        match change {
            Change::System => {
                let host = self.pick(&hosts);
                eprintln!("note: {change:?} on {host}");
                sim.change(&host);
                self.unbuilt.remove(&host);
            }
            Change::BuildFailed => {
                let host = self.pick(&hosts);
                eprintln!("note: {change:?} on {host}");
                let built = sim.change(&host);
                sim.nix().fail(&built.derivation.path);
                self.unbuilt.insert(host);
            }
            Change::ActivationFailed => {
                let host = self.pick(&hosts);
                eprintln!("note: {change:?} on {host}");
                sim.change(&host);
                self.unbuilt.remove(&host);
                sim.host(&host).machine().fail();
                self.failing.insert(host);
            }
            Change::AppAdded => {
                let absent: Vec<Name> = (Workload::apps())
                    .filter(|app| !locket.apps.contains_key(app))
                    .collect();
                let name = self.pick(&absent);
                let on = self.subset(&hosts);
                let hostnames = (name == SITE).then_some(HOSTNAME);
                locket.apps.insert(name, app(on, hostnames));
            }
            Change::AppMoved => {
                let present: Vec<Name> = locket.apps.keys().cloned().collect();
                let name = self.pick(&present);
                let moved = locket.apps.get_mut(&name).expect("a present app");
                let mut on = self.subset(&hosts);
                while on == moved.hosts {
                    on = self.subset(&hosts);
                }
                moved.hosts = on;
            }
            Change::AppRemoved => {
                let present: Vec<Name> = locket.apps.keys().cloned().collect();
                locket.apps.remove(&self.pick(&present));
            }
            Change::Placed => {
                let placements = Workload::placements(&locket);
                let (host, placed) = self.pick(&placements);
                let held = locket.hosts[&host].roles.contains(&placed);
                if placed == Role::Builder {
                    let builder = locket.with(Role::Builder).next().cloned();
                    role(&mut locket, &builder.expect("a builder"), placed, false);
                }
                role(&mut locket, &host, placed, !held);
            }
            Change::Replicated | Change::Rejoined => {
                let diverged = change == Change::Rejoined;
                let followers: Vec<Name> = self.followers(&locket, diverged).collect();
                let follower = self.pick(&followers);
                eprintln!("note: {change:?} on {follower}");
                role(&mut locket, &follower, Role::Replica, true);
                if diverged {
                    self.stores.rejoined.insert(follower.clone());
                }
                self.stores.stored.insert(follower);
            }
            Change::Unreplicated => {
                let replica = replica(&locket).expect("a replica");
                role(&mut locket, &replica, Role::Replica, false);
            }
            Change::Promoted => self.promote(&mut locket),
            Change::Lost => {
                let host = self.pick(&LINUX);
                eprintln!("note: {change:?} on {host}");
                self.lose(&mut locket, &host);
                sim.host(&host).lose().await;
                self.failing.remove(&host);
            }
        }
        sim.configure(|configured| *configured = locket);
    }

    /// Returns the replica of `locket` if the running declaration makes it one too.
    fn promotable(&self, locket: &Locket) -> Option<Name> {
        replica(locket).filter(|replica| self.stores.running.contains(replica))
    }

    /// Declares the replica of `locket` the primary, and the primary a host with neither role,
    /// whose store may now hold events the new primary lacks.
    fn promote(&mut self, locket: &mut Locket) {
        let replica = self
            .promotable(locket)
            .expect("a replica of the running declaration");
        let primary = primary(locket);
        role(locket, &primary, Role::Database, false);
        role(locket, &replica, Role::Replica, false);
        role(locket, &replica, Role::Database, true);
        self.stores.diverged.insert(primary);
    }

    /// Records that `host` lost its disk: its store is empty. A lost primary's replica, if the
    /// running declaration makes it one too, is declared the primary in `locket`; a primary with
    /// no such replica begins again empty, so every other store holds events it lacks.
    fn lose(&mut self, locket: &mut Locket, host: &Name) {
        if *host == primary(locket) {
            match self.promotable(locket) {
                Some(_) => self.promote(locket),
                None => {
                    let others = self.stores.stored.iter().filter(|other| *other != host);
                    self.stores.diverged.extend(others.cloned());
                }
            }
        }
        self.stores.diverged.remove(host);
        if !locket.hosts[host].roles.contains(&Role::Replica) && *host != primary(locket) {
            self.stores.stored.remove(host);
        }
    }

    /// Returns the apps a workload adds, moves and removes.
    fn apps() -> impl Iterator<Item = Name> {
        [SITE, PROVER].into_iter()
    }

    /// Returns each role that a Linux host can get or give up: `builder`, which moves to it, and
    /// `edge`, added, or removed while another Linux host keeps it.
    fn placements(locket: &Locket) -> Vec<(Name, Role)> {
        let having = |host: &Name, role: Role| locket.hosts[host].roles.contains(&role);
        let edges = LINUX.iter().filter(|host| having(host, Role::Edge)).count();
        let builder = |host: &Name| !having(host, Role::Builder);
        let edge = |host: &Name| !having(host, Role::Edge) || edges > 1;
        let builders = LINUX.into_iter().filter(builder);
        let builders = builders.map(|host| (host, Role::Builder));
        let edges = LINUX.into_iter().filter(edge);
        let edges = edges.map(|host| (host, Role::Edge));
        builders.chain(edges).collect()
    }

    /// Returns each Linux host that can become a replica, neither the primary nor a replica,
    /// whose store may hold events the primary lacks if `diverged`, and is a prefix of the
    /// primary's otherwise.
    fn followers<'a>(
        &'a self,
        locket: &'a Locket,
        diverged: bool,
    ) -> impl Iterator<Item = Name> + 'a {
        let roles = |host: &Name| &locket.hosts[host].roles;
        LINUX.into_iter().filter(move |host| {
            !roles(host).contains(&Role::Database)
                && !roles(host).contains(&Role::Replica)
                && self.stores.diverged.contains(host) == diverged
                && replica(locket).is_none()
        })
    }

    /// Returns one of `from`, drawn from the seed.
    fn pick<T: Clone>(&mut self, from: &[T]) -> T {
        from[self.random.random_range(0..from.len())].clone()
    }

    /// Returns a subset of `hosts` that is not empty, drawn from the seed.
    fn subset(&mut self, hosts: &[Name]) -> Vec<Name> {
        loop {
            let subset: Vec<Name> = (hosts.iter())
                .filter(|_| self.random.random_bool(0.5))
                .cloned()
                .collect();
            if !subset.is_empty() {
                return subset;
            }
        }
    }
}

/// Returns the primary of `locket`.
///
/// # Panics
///
/// Panics if no host is the primary, which a workload never draws.
fn primary(locket: &Locket) -> Name {
    let primary = locket.with(Role::Database).next();
    primary.cloned().expect("a primary")
}

/// Returns the replica of `locket`, if it has one. A workload declares at most one.
fn replica(locket: &Locket) -> Option<Name> {
    locket.with(Role::Replica).next().cloned()
}

/// Adds `role` to `host` in `locket` if `held`, and otherwise removes it.
fn role(locket: &mut Locket, host: &Name, role: Role, held: bool) {
    let roles = &mut locket.hosts.get_mut(host).expect("a host").roles;
    if held {
        roles.insert(role);
    } else {
        roles.remove(&role);
    }
}
