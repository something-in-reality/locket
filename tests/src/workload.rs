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

/// The hosts whose roles and apps a workload changes, and which it loses: the canonical locket's
/// Linux hosts. The Mac, `laptop`, is the only builder of its platform, and the machine the
/// command runs on. An app is built on Linux, and a host that builds another platform fetches it
/// from its own cache, which lacks it, so an app runs only on Linux hosts.
const LINUX: [Name; 2] = [CLOUD, GUEST];

/// A kind of change that a workload draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    /// A module of a host changed, so the host's system changed.
    System,
    /// An app was added on some Linux hosts.
    AppAdded,
    /// An app moved to other Linux hosts.
    AppMoved,
    /// An app was removed.
    AppRemoved,
    /// The role `builder` moved to the other Linux host, or a Linux host gained or lost the role
    /// `edge`: a component of the release was placed on other hosts.
    Placed,
    /// A Linux host became a replica.
    Replicated,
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
    pub const ALL: [Change; 11] = [
        Change::System,
        Change::AppAdded,
        Change::AppMoved,
        Change::AppRemoved,
        Change::Placed,
        Change::Replicated,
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
    /// Whether the database lost acknowledged events: a follower was promoted, or the primary
    /// was lost with no follower.
    cut: bool,
}

/// Draws from the seed the changes a person makes to the canonical locket, one at a time:
/// [`Change`]. Each change is valid by the files' rules: one primary, a builder for each platform,
/// an edge, and a replica only on a host whose store is a prefix of the primary's. A change the
/// files refuse anyway is undone and counted ([`Workload::deployed`]). A failed build or
/// activation lasts until the next change, which a person makes after repairing it.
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
    pub const REACHED: [Reached; 16] = [
        Reached::Drawn(Change::System),
        Reached::Drawn(Change::AppAdded),
        Reached::Drawn(Change::AppMoved),
        Reached::Drawn(Change::AppRemoved),
        Reached::Drawn(Change::Placed),
        Reached::Drawn(Change::Replicated),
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

    /// Returns whether the database lost acknowledged events, as a promoted follower or a primary
    /// lost with no follower loses them by design.
    #[must_use]
    pub fn cut(&self) -> bool {
        self.stores.cut
    }

    /// Repairs what the previous change broke ([`Workload::heal`]), then draws a change, applies
    /// it to `sim`'s files, nix, or a machine, and counts it. Returns its kind.
    pub async fn change(&mut self, sim: &Sim) -> Change {
        self.heal(sim);
        let locket = sim.nix().locket();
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

    /// Repairs what the last change broke, as a person does: activations succeed again, and each
    /// host whose system fails to build changes to one that builds.
    pub fn heal(&mut self, sim: &Sim) {
        for host in std::mem::take(&mut self.failing) {
            sim.host(&host).machine().succeed();
        }
        for host in std::mem::take(&mut self.unbuilt) {
            sim.nix().change(&host);
        }
    }

    /// Returns whether `change` has a host or an app to apply to in `locket`.
    fn possible(&self, locket: &Locket, change: Change) -> bool {
        match change {
            Change::System | Change::BuildFailed | Change::ActivationFailed | Change::Lost => true,
            Change::AppAdded => Workload::apps().any(|app| !locket.apps.contains_key(&app)),
            Change::AppMoved | Change::AppRemoved => !locket.apps.is_empty(),
            Change::Placed => !Workload::placements(locket).is_empty(),
            Change::Replicated => self.followers(locket).next().is_some(),
            Change::Unreplicated | Change::Promoted => replica(locket).is_some(),
        }
    }

    /// Applies `change` to `sim`, whose locket's file is `locket`.
    async fn apply(&mut self, sim: &Sim, mut locket: Locket, change: Change) {
        let hosts: Vec<Name> = locket.hosts.keys().cloned().collect();
        match change {
            Change::System => {
                let host = self.pick(&hosts);
                eprintln!("note: {change:?} on {host}");
                sim.nix().change(&host);
                self.unbuilt.remove(&host);
            }
            Change::BuildFailed => {
                let host = self.pick(&hosts);
                eprintln!("note: {change:?} on {host}");
                let built = sim.nix().change(&host);
                sim.nix().fail(&built.derivation.path);
                self.unbuilt.insert(host);
            }
            Change::ActivationFailed => {
                let host = self.pick(&hosts);
                eprintln!("note: {change:?} on {host}");
                sim.nix().change(&host);
                self.unbuilt.remove(&host);
                sim.host(&host).machine().fail();
                self.failing.insert(host);
            }
            Change::AppAdded => {
                let absent: Vec<Name> = (Workload::apps())
                    .filter(|app| !locket.apps.contains_key(app))
                    .collect();
                let name = self.pick(&absent);
                let on = self.subset(&LINUX);
                let hostnames = (name == SITE).then_some(HOSTNAME);
                locket.apps.insert(name, app(on, hostnames));
            }
            Change::AppMoved => {
                let present: Vec<Name> = locket.apps.keys().cloned().collect();
                let name = self.pick(&present);
                let moved = locket.apps.get_mut(&name).expect("a present app");
                let mut on = self.subset(&LINUX);
                while on == moved.hosts {
                    on = self.subset(&LINUX);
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
                    for other in LINUX {
                        role(&mut locket, &other, Role::Builder, false);
                    }
                }
                role(&mut locket, &host, placed, !held);
            }
            Change::Replicated => {
                let followers: Vec<Name> = self.followers(&locket).collect();
                let follower = self.pick(&followers);
                role(&mut locket, &follower, Role::Replica, true);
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

    /// Declares the replica of `locket` the primary, and the primary a host with neither role,
    /// whose store may now hold events the new primary lacks.
    fn promote(&mut self, locket: &mut Locket) {
        let replica = replica(locket).expect("a replica");
        let primary = primary(locket);
        role(locket, &primary, Role::Database, false);
        role(locket, &replica, Role::Replica, false);
        role(locket, &replica, Role::Database, true);
        self.stores.diverged.insert(primary);
        self.stores.cut = true;
    }

    /// Records that `host` lost its disk: its store is empty. A lost primary's replica is declared
    /// the primary in `locket`; a primary with no replica begins again empty, so every other
    /// store holds events it lacks.
    fn lose(&mut self, locket: &mut Locket, host: &Name) {
        if *host == primary(locket) {
            self.stores.cut = true;
            match replica(locket) {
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

    /// Returns each role of a Linux host that can be added or removed: the role `builder`, which
    /// moves to the Linux host without it, and the role `edge`, added or removed while another
    /// edge remains.
    ///
    /// A second builder of Linux fetches its system from its own cache, which lacks it, so one
    /// Linux host is the builder.
    fn placements(locket: &Locket) -> Vec<(Name, Role)> {
        let having = |host: &Name, role: Role| locket.hosts[host].roles.contains(&role);
        let edges = LINUX.iter().filter(|host| having(host, Role::Edge)).count();
        let moved = (LINUX.into_iter()).filter(|host| !having(host, Role::Builder));
        let edged = (LINUX.into_iter()).filter(|host| !having(host, Role::Edge) || edges > 1);
        let builders = moved.map(|host| (host, Role::Builder));
        builders
            .chain(edged.map(|host| (host, Role::Edge)))
            .collect()
    }

    /// Returns each Linux host that can become a replica: neither the primary nor a replica, and
    /// with no event the primary lacks.
    fn followers<'a>(&'a self, locket: &'a Locket) -> impl Iterator<Item = Name> + 'a {
        let roles = |host: &Name| &locket.hosts[host].roles;
        LINUX.into_iter().filter(move |host| {
            !roles(host).contains(&Role::Database)
                && !roles(host).contains(&Role::Replica)
                && !self.stores.diverged.contains(host)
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
