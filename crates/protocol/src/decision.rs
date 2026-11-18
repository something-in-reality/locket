//! The pure decisions over the folds. Each takes the folds it reads and nothing else: no clock, no
//! I/O. Converge reads [`switch`] and [`missing`], a builder [`unbuilt`], a holder [`keep`], the
//! `belmont` command [`overview`].

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Host, Id, Name};
use log::Record;
use nix::System;
use object::Closure;

use crate::fold::{Deploys, Newest, Statuses};
use crate::record::{Build, Declaration, Deploy, Status};
use crate::topology::Ids;

/// Returns the system `host` switches to from `running`, and its closure: the system of its
/// newest successful `Deploy`, when that is another system and the log holds no failed `Status`
/// from `host` for it newer than the newest successful `Deploy` naming it. A `Deploy` of the
/// system appended after a failed switch re-arms the switch.
#[must_use]
pub fn switch<'a>(
    deploys: &'a Deploys,
    statuses: &Statuses,
    host: Id<Host>,
    running: &System,
) -> Option<&'a (System, Closure)> {
    let target = deploys.succeeded(host)?.payload.result.as_ref().ok()?;
    let (system, _) = target;
    (system != running && !held_failure(deploys, statuses, host, system)).then_some(target)
}

/// Returns whether the log is missing `status` from `host`: for a successful switch, its newest
/// successful `Status` names another system; for a failed one, the log holds no failed `Status`
/// from `host` for that system newer than the newest successful `Deploy` naming it.
#[must_use]
pub fn missing(deploys: &Deploys, statuses: &Statuses, host: Id<Host>, status: &Status) -> bool {
    match status.result {
        Ok(()) => statuses
            .succeeded(host)
            .is_none_or(|held| held.payload.system != status.system),
        Err(_) => !held_failure(deploys, statuses, host, &status.system),
    }
}

/// Returns whether the log holds a failed `Status` from `host` for `system` newer than `host`'s
/// newest successful `Deploy` naming `system`. Such a failure stops converge from switching to
/// `system`; a later `Deploy` of `system` re-arms the switch.
fn held_failure(deploys: &Deploys, statuses: &Statuses, host: Id<Host>, system: &System) -> bool {
    statuses.failed(host, system).is_some_and(|failed| {
        deploys
            .deployed(host, system)
            .is_none_or(|(deployed, _)| deployed < failed)
    })
}

/// Returns what `builder` has yet to build: each host the newest declaration assigns it that has
/// no `Deploy` for that declaration, successful or failed, with the host's build, in the order of
/// the hosts' names.
#[must_use]
pub fn unbuilt<'a>(
    declarations: &'a Newest<Declaration>,
    deploys: &Deploys,
    builder: Id<Host>,
) -> Vec<(Id<Host>, &'a Build)> {
    let Some(declaration) = declarations.get() else {
        return Vec::new();
    };
    let deployed = |host: Id<Host>| {
        deploys
            .get(host)
            .is_some_and(|deploy| deploy.payload.declaration >= declaration.offset)
    };
    assigned(&declaration.payload, builder)
        .filter(|(host, _)| !deployed(*host))
        .collect()
}

/// Returns each host whose build `declaration` assigns to `builder`, with its build, in the order
/// of the hosts' names. A build naming a host or a builder the topology lacks is assigned to none.
fn assigned(
    declaration: &Declaration,
    builder: Id<Host>,
) -> impl Iterator<Item = (Id<Host>, &Build)> {
    let hosts = declaration.topology.hosts();
    declaration
        .builds
        .iter()
        .filter(move |(_, build)| {
            build
                .builder
                .as_ref()
                .and_then(|name| hosts.get(name))
                .is_some_and(|id| *id == builder)
        })
        .filter_map(|(name, build)| Some((*hosts.get(name)?, build)))
}

/// Returns the closures `holder` keeps.
///
/// An object host keeps the closure of every build the newest declaration names, and for each host
/// the newest declaration's topology names, the closure of its newest successful `Deploy` and of
/// the system its newest successful `Status` names. A builder keeps the closure of each build the
/// newest declaration assigns it, and the closures of the systems of each host whose newest
/// `Deploy` it authored. Any other host keeps nothing.
#[must_use]
pub fn keep(
    declarations: &Newest<Declaration>,
    deploys: &Deploys,
    statuses: &Statuses,
    holder: Id<Host>,
) -> BTreeSet<Closure> {
    let Some(declaration) = declarations.get() else {
        return BTreeSet::new();
    };
    let ids = Ids::from(&declaration.payload.topology);
    let object = ids.holds_objects(holder);
    let derivations: Vec<Closure> = if object {
        let builds = declaration.payload.builds.values();
        builds.map(|build| build.closure).collect()
    } else {
        let builds = assigned(&declaration.payload, holder);
        builds.map(|(_, build)| build.closure).collect()
    };
    let authored = |host: Id<Host>| {
        ids.builds(holder)
            && deploys
                .get(host)
                .is_some_and(|deploy| deploy.author == EndpointId::from(holder))
    };
    let hosts = declaration.payload.topology.hosts().values().copied();
    let systems = hosts
        .filter(|host| object || authored(*host))
        .flat_map(|host| {
            let deployed = deploys
                .succeeded(host)
                .and_then(|deploy| deploy.payload.result.as_ref().ok())
                .map(|(_, closure)| *closure);
            let running = statuses
                .succeeded(host)
                .and_then(|status| deploys.closure(host, &status.payload.system));
            deployed.into_iter().chain(running)
        });
    derivations.into_iter().chain(systems).collect()
}

/// One host's line of the overview: its newest `Deploy`, the system declared for it or that
/// build's error; its newest successful `Status`, the system it runs; and its failed switch to
/// the declared system, which converge holds back from until the next `Deploy` of that system.
/// Each record carries its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Overview<'a> {
    /// The host's id.
    pub host: Id<Host>,
    /// The host's newest `Deploy`.
    pub declared: Option<&'a Record<Deploy>>,
    /// The host's newest successful `Status`.
    pub running: Option<&'a Record<Status>>,
    /// The host's newest `Status`, when it is a failed switch to the system of its newest
    /// successful `Deploy` that converge holds.
    pub failed: Option<&'a Record<Status>>,
}

/// Returns the overview of each host the newest declaration's topology names, by name.
#[must_use]
pub fn overview<'a>(
    declarations: &'a Newest<Declaration>,
    deploys: &'a Deploys,
    statuses: &'a Statuses,
) -> BTreeMap<&'a Name, Overview<'a>> {
    let hosts = declarations
        .get()
        .map(|declaration| declaration.payload.topology.hosts());
    hosts
        .into_iter()
        .flatten()
        .map(|(name, &host)| {
            let target = deploys
                .succeeded(host)
                .and_then(|deploy| deploy.payload.result.as_ref().ok())
                .map(|(system, _)| system);
            let failed = statuses.get(host).filter(|status| {
                status.payload.result.is_err()
                    && target.is_some_and(|system| {
                        status.payload.system == *system
                            && held_failure(deploys, statuses, host, system)
                    })
            });
            let overview = Overview {
                host,
                declared: deploys.get(host),
                running: statuses.succeeded(host),
                failed,
            };
            (name, overview)
        })
        .collect()
}
