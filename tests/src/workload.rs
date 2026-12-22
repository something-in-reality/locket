//! A workload over a simulation: [`Workload`] draws from the seed the changes a person makes to
//! the canonical locket, one at a time, each valid by the files' rules, for a test to deploy
//! under the schedule of faults; then it repairs what it broke, so that the healed locket can
//! converge.

use std::collections::BTreeSet;

use manifest::Locket;
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use schema::Name;
use schema::test::{CLOUD, GUEST, HOSTNAME, SITE};

use crate::{Builder, Exit, PLAIN, Reached, Refusal, Shown, Sim, app, locket};

/// The app a workload adds beside the canonical locket's `site`, the flake input of its name.
const PROVER: Name = Name::from_static("prover");

/// The flake of [`PROVER`], which builds the guest `prover`.
const PROVER_FLAKE: &str = "github:test/prover";

/// The hosts that a workload loses, and moves the builder and the edge between: the canonical
/// locket's Linux hosts. The Mac, `laptop`, is the machine the command runs on. An app runs on any
/// host.
const LINUX: [Name; 2] = [CLOUD, GUEST];

/// A kind of change that a workload draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    /// A module of a host changed, so the host's system changed.
    System,
    /// An app was added.
    AppAdded,
    /// An app moved to another host.
    AppMoved,
    /// An app was removed.
    AppRemoved,
    /// The builder or the edge moved to the other Linux host.
    Placed,
    /// A host's system changed to one whose build fails.
    BuildFailed,
    /// A host's system changed, and its activations fail until the next change.
    ActivationFailed,
    /// A Linux host lost its disk and was installed again.
    Lost,
}

impl Change {
    /// Every kind of change.
    pub const ALL: [Change; 8] = [
        Change::System,
        Change::AppAdded,
        Change::AppMoved,
        Change::AppRemoved,
        Change::Placed,
        Change::BuildFailed,
        Change::ActivationFailed,
        Change::Lost,
    ];
}

/// Draws from the seed the changes a person makes to the canonical locket, one at a time:
/// [`Change`]. Each change is valid by the files' rules, and one the files refuse anyway is undone
/// and counted ([`Workload::deployed`]). A failed build or activation lasts until the next change,
/// which a person makes after repairing it.
///
/// It writes a `note:` for each change and each deploy's end, which a failing test shows.
#[derive(Debug)]
pub struct Workload {
    random: StdRng,
    /// The hosts whose declared system fails to build.
    unbuilt: BTreeSet<Name>,
    /// The hosts whose activations fail.
    failing: BTreeSet<Name>,
    /// The locket's file before the last change, which a refusal restores.
    before: Option<Locket>,
}

impl Workload {
    /// The states a workload's test counts: each kind of change drawn, and each way its deploys
    /// ended other than converged.
    pub const REACHED: [Reached; 13] = [
        Reached::Drawn(Change::System),
        Reached::Drawn(Change::AppAdded),
        Reached::Drawn(Change::AppMoved),
        Reached::Drawn(Change::AppRemoved),
        Reached::Drawn(Change::Placed),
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
        self.before = Some(locket.clone());
        let possible: Vec<Change> = (Change::ALL.into_iter())
            .filter(|change| self.possible(&locket, *change))
            .collect();
        let change = possible[self.random.random_range(0..possible.len())];
        self.apply(sim, locket, change).await;
        sim.reach(Reached::Drawn(change));
        let configured = sim.nix().locket();
        let apps = (configured.apps.iter()).map(|(app, declared)| (app, &declared.host));
        eprintln!(
            "note: drew {change:?} at {:?}; builder {:?}; edge {:?}; apps {:?}",
            sim.now(),
            configured.builder,
            configured.edge,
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
                if let Some(locket) = self.before.take() {
                    sim.configure(|configured| *configured = locket);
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
            sim.change(&host);
        }
    }

    /// Returns whether `change` has a host or an app to apply to in `locket`.
    fn possible(&self, locket: &Locket, change: Change) -> bool {
        match change {
            Change::System
            | Change::Placed
            | Change::BuildFailed
            | Change::ActivationFailed
            | Change::Lost => true,
            Change::AppAdded => Workload::apps().any(|app| !locket.apps.contains_key(&app)),
            Change::AppMoved | Change::AppRemoved => !locket.apps.is_empty(),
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
                let on = self.pick(&hosts);
                let hostnames = (name == SITE).then_some(HOSTNAME);
                locket.apps.insert(name, app(on, hostnames));
            }
            Change::AppMoved => {
                let present: Vec<Name> = locket.apps.keys().cloned().collect();
                let name = self.pick(&present);
                let moved = locket.apps.get_mut(&name).expect("a present app");
                let others: Vec<Name> = (hosts.iter())
                    .filter(|host| **host != moved.host)
                    .cloned()
                    .collect();
                moved.host = self.pick(&others);
            }
            Change::AppRemoved => {
                let present: Vec<Name> = locket.apps.keys().cloned().collect();
                locket.apps.remove(&self.pick(&present));
            }
            Change::Placed => {
                let Locket { builder, edge, .. } = &mut locket;
                let moved = if self.random.random_bool(0.5) {
                    builder
                } else {
                    edge
                };
                let mut others = LINUX.into_iter();
                *moved = others.find(|host| moved.as_ref() != Some(host));
            }
            Change::Lost => {
                let host = self.pick(&LINUX);
                eprintln!("note: {change:?} on {host}");
                sim.host(&host).lose().await;
                self.failing.remove(&host);
            }
        }
        sim.configure(|configured| *configured = locket);
    }

    /// Returns the apps a workload adds, moves and removes.
    fn apps() -> impl Iterator<Item = Name> {
        [SITE, PROVER].into_iter()
    }

    /// Returns one of `from`, drawn from the seed.
    fn pick<T: Clone>(&mut self, from: &[T]) -> T {
        from[self.random.random_range(0..from.len())].clone()
    }
}
