//! [`Plan`]: what a declaration changes against what a run observed, decided purely, and what
//! `diff` prints of it.

use std::sync::Arc;

use control::{Change, Declaration, Folds, fold::Ref};

use identity::{Host, Id, Name};
use log::Record;
use nix::System;
use provider::Action;

use crate::evaluate::Declared;
use crate::machines::Driven;
use crate::observe::Observed;
use crate::provide::Provided;
use crate::render::{self, Count, Detail, Heading, Layout, Line, Mark, Section};
use crate::{Linked, Refusal, Unmet};

/// What a plan is read against, as its heading says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Against {
    /// Nothing: no store host answered within [`log::ANSWER`].
    Nothing,
    /// The newest `Declaration` the log holds, or none.
    Newest(Option<Record<Declaration>>),
}

impl Against {
    /// Returns the newest `Declaration`, when the log answered and holds one.
    #[must_use]
    pub fn newest(&self) -> Option<&Record<Declaration>> {
        match self {
            Against::Nothing | Against::Newest(None) => None,
            Against::Newest(Some(newest)) => Some(newest),
        }
    }
}

/// How one host's system and machine change.
#[derive(Debug, Clone)]
pub struct HostPlan {
    /// The host.
    pub host: Name,
    /// Its id.
    pub id: Id<Host>,
    /// How its system changes from the log's newest `Declaration`.
    pub change: Change,
    /// Its system: the declared one, or the held one of a removed host.
    pub system: System,
    /// The change its driver planned of its machine.
    pub machine: Option<provider::Change>,
    /// Why its machine is skipped: its driver could not read it, what holds it not answering
    /// ([`provider::Machines::unavailable`]). Its system is declared, and `deploy` does not wait
    /// for it.
    pub skipped: Option<Arc<provider::Error>>,
    /// What differs from the held system's configuration, where this machine holds it.
    pub changes: Vec<String>,
    /// Whether `deploy` brings the host in on this machine, a Mac ([`crate::darwin::brought_in`]):
    /// its line is a new host's.
    pub brought_in: bool,
}

/// What a declaration changes: each host's system and machine against the log's newest
/// `Declaration`, the hosts that reboot into theirs, and what `diff` notes beside them.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The locket's name.
    pub locket: Name,
    /// What the plan is read against.
    pub against: Against,
    /// Each host, in the order of their names; a removed host after the declared ones.
    pub hosts: Vec<HostPlan>,
    /// The machines deleted of hosts neither declared nor named by the newest `Declaration`.
    pub orphans: Vec<(Name, provider::Change)>,
    /// The hosts that reboot into their new systems.
    pub reboots: Vec<Name>,
    /// What `diff` notes beside the plan.
    pub notes: Vec<String>,
}

/// Checks that a driver of `linked` makes each host's machine of `declared`.
///
/// # Errors
///
/// [`Refusal::Unmade`] for a host whose kind no linked driver makes, naming the feature that
/// links one.
pub fn made(declared: &Declared, linked: &Linked<'_>) -> Result<(), Refusal> {
    let unmade = (declared.hosts.iter()).find(|(_, host)| linked.driver(&host.kind).is_none());
    match unmade {
        Some((name, host)) => Err(Refusal::Unmade {
            host: name.clone(),
            kind: host.kind.clone(),
            feature: linked.feature_making(&host.kind),
        }),
        None => Ok(()),
    }
}

/// Returns what `declared` requires, each host with whether it has reported on the log as `log`
/// folds it ([`provider::Host::reported`]), `None` where no store host answered.
///
/// Where the log answered, a host has reported once it holds a `Status` of it, which its daemon
/// appends as the newest `Declaration` names it; while the log holds no `Declaration`, whether a
/// store host has is unknown, as one of them leads it. Where none answered, a store host has
/// not, and whether any other has is unknown: a driver replaces the machine of a store host it
/// has not marked reported, as no log tells one that never led from one that does not answer.
#[must_use]
pub fn reported(declared: &Declared, log: Option<&Folds>) -> provider::Required {
    let topology = &declared.topology;
    let folds = log.map(Folds::borrow);
    let mut required = declared.required.clone();
    for host in required.hosts.values_mut() {
        host.reported = match &folds {
            Some(folds) if folds.declaration().is_none() && topology.stores(host.id) => None,
            Some(folds) => Some(folds.statuses().get(host.id).is_some()),
            None => topology.stores(host.id).then_some(false),
        };
    }
    required
}

impl Plan {
    /// Returns the plan of `declared` against `observed`, with `driven`'s plans of the machines
    /// and `provided`'s of the providers `linked`.
    ///
    /// # Errors
    ///
    /// - [`Refusal::Declaration`] if a host's platform has no builder: no host of that platform
    ///   runs the unit `builder` ([`control::Topology::buildable`]).
    /// - [`Refusal::Unmet`] if every provider planned and a requirement none satisfies remains.
    /// - [`Refusal::Relay`] if the declared relay differs from the newest `Declaration`'s.
    /// - [`Refusal::Declaration`] if the newest `Declaration` refuses the topology
    ///   ([`Ref::kept`]).
    pub fn new(
        declared: &Declared,
        observed: &Observed,
        driven: &Driven<'_>,
        provided: &Provided<'_>,
        linked: &Linked<'_>,
    ) -> Result<Plan, Refusal> {
        let platforms = (declared.hosts.values()).map(|host| (host.id, host.platform));
        declared.topology.buildable(&platforms.collect())?;
        if let Some(plans) = provided.planned() {
            let mut unmet = declared.required.unmet(plans.iter().map(|(_, plan)| *plan));
            unmet.retain(|requirement| !driven.satisfies(requirement));
            let requirements: Vec<Unmet> = (unmet.into_iter())
                .map(|requirement| Unmet {
                    reasons: (plans.iter())
                        .filter_map(|(name, plan)| Some((*name, plan.unmet.get(&requirement)?)))
                        .map(|(name, reason)| (name, reason.clone()))
                        .collect(),
                    requirement,
                })
                .collect();
            if !requirements.is_empty() {
                return Err(Refusal::Unmet {
                    requirements,
                    feature: linked.feature_providing(),
                });
            }
        }
        let folds = observed.log.as_ref().map(|folds| folds.borrow());
        let mut plan = Plan::against(declared, observed, folds.as_ref())?;
        for planned in &mut plan.hosts {
            planned.machine = driven.change(&planned.host).cloned();
            planned.skipped = driven.unavailable(&planned.host).cloned();
        }
        let orphans = (driven.changes())
            .filter(|(_, host, _)| !plan.hosts.iter().any(|planned| planned.host == **host));
        plan.orphans = (orphans.map(|(_, host, change)| (host.clone(), change.clone()))).collect();
        plan.notes.extend(driven.notes().cloned());
        Ok(plan)
    }

    /// Returns the plan of `declared` against `observed` and the log's folds `folds`, `None`
    /// when the log did not answer.
    fn against(
        declared: &Declared,
        observed: &Observed,
        folds: Option<&Ref<'_>>,
    ) -> Result<Plan, Refusal> {
        let against = match folds {
            Some(folds) => {
                folds.kept(&declared.topology)?;
                Against::Newest(folds.declaration().cloned())
            }
            None => Against::Nothing,
        };
        let newest = against.newest().map(|newest| &newest.payload);
        if let Some(newest) = newest
            && newest.relay() != declared.relay.as_ref()
        {
            return Err(Refusal::Relay {
                declared: declared.relay.clone(),
                held: newest.relay().cloned(),
            });
        }
        let mut hosts = Vec::new();
        let mut reboots = Vec::new();
        let mut notes = Vec::new();
        for (name, host) in &declared.hosts {
            let system = host.system();
            let held = newest.and_then(|newest| newest.build(host.id));
            let change = match held.map(control::Build::system) {
                None => Change::New,
                Some(held) if held == system => Change::Unchanged,
                Some(_) => Change::Changes,
            };
            let configuration = observed.held.get(name);
            let changes = match (change, configuration) {
                (Change::Changes, Some(held)) => held.changes(&host.configuration),
                _ => Vec::new(),
            };
            if change == Change::Changes
                && configuration.is_some_and(|held| held.reboots(&host.configuration))
            {
                reboots.push(name.clone());
                notes.push(format!(
                    "host `{name}` reboots into its new system, whose boot or filesystems change"
                ));
            }
            hosts.push(HostPlan {
                host: name.clone(),
                id: host.id,
                change,
                system,
                machine: None,
                skipped: None,
                changes,
                brought_in: false,
            });
        }
        let removed = newest.into_iter().flat_map(|newest| {
            let hosts = newest.topology().hosts().iter();
            let removed = hosts.filter(|(name, _)| !declared.hosts.contains_key(*name));
            removed.filter_map(|(name, id)| {
                let system = newest.build(*id)?.system();
                Some(HostPlan {
                    host: name.clone(),
                    id: *id,
                    change: Change::Removed,
                    system,
                    machine: None,
                    skipped: None,
                    changes: Vec::new(),
                    brought_in: false,
                })
            })
        });
        hosts.extend(removed);
        notes.extend(declared.notes.iter().cloned());
        Ok(Plan {
            locket: declared.locket.clone(),
            against,
            hosts,
            orphans: Vec::new(),
            reboots,
            notes,
        })
    }

    /// Returns whether the plan changes a host's system or machine.
    #[must_use]
    pub fn changes(&self) -> bool {
        let lines = self.hosts.iter().map(line);
        !self.orphans.is_empty() || lines.into_iter().any(|line| line.mark != Mark::Unchanged)
    }

    /// Returns the hosts whose machines the plan deletes, which `deploy` asks for.
    #[must_use]
    pub fn deletions(&self) -> Vec<Name> {
        let hosts = (self.hosts.iter()).filter_map(|planned| {
            let change = planned.machine.as_ref()?;
            Some((&planned.host, change))
        });
        let all = hosts.chain(self.orphans.iter().map(|(host, change)| (host, change)));
        let deleted = all.filter(|(_, change)| change.action == Action::Delete);
        deleted.map(|(host, _)| host.clone()).collect()
    }

    /// Returns the plan's section: its heading, the locket and what it is read against, and a
    /// line for each host; and the count of the lines' marks.
    #[must_use]
    pub(crate) fn section(&self, layout: &Layout) -> (Section, Count) {
        let against = match &self.against {
            Against::Nothing => format!(
                " · no store host answered within {} · every host is new",
                render::duration(log::ANSWER)
            ),
            Against::Newest(Some(newest)) => format!(" · {}", layout.time(newest.time)),
            Against::Newest(None) => String::new(),
        };
        let heading = format!("{}  {}{against}", Heading("machines"), self.locket);
        let mut lines: Vec<Line> = self.hosts.iter().map(line).collect();
        lines.extend(self.orphans.iter().map(|(host, change)| {
            Line::new(Mark::Remove, host.as_str().into()).with(Detail::Items(machine(change)))
        }));
        let count = lines.iter().map(|line| line.mark).collect();
        (Section(vec![(heading, lines)]), count)
    }

    /// Returns the plan and `provided`'s as `diff` prints them, then their totals.
    #[must_use]
    pub fn render(&self, provided: &Provided<'_>, layout: &Layout) -> String {
        let (machines, hosts) = self.section(layout);
        let sections = provided.sections();
        let mut all = vec![(&machines, &hosts, "host")];
        all.extend(
            sections
                .iter()
                .map(|(section, count)| (section, count, "resource")),
        );
        render::plans(&all, layout)
    }
}

/// Returns the line of `planned`, its detail by case: `new machine <hash>` for a machine created,
/// `new <hash>` for a new host and one brought in, a changed host's changes with the hash after
/// the last, and otherwise the system's version. The items of its machine's change follow.
#[must_use]
pub fn line(planned: &HostPlan) -> Line {
    let hash = planned.system.store_path().short().to_string();
    let hash = hash
        .rsplit_once(' ')
        .map_or(hash.as_str(), |(_, hash)| hash);
    let action = planned.machine.as_ref().map(|change| change.action);
    let created = action == Some(Action::Create);
    let mark = match (planned.change, action) {
        (_, Some(Action::Create)) => Mark::New,
        _ if planned.brought_in => Mark::New,
        (_, Some(Action::Replace)) => Mark::Replace,
        (_, Some(Action::Delete)) => Mark::Remove,
        (Change::Unchanged, Some(Action::Update)) => Mark::Change,
        (change, _) => Mark::from(change),
    };
    let detail = match (planned.change, planned.changes.as_slice()) {
        _ if created => Detail::Text(format!("new machine {hash}")),
        _ if planned.brought_in || planned.change == Change::New => {
            Detail::Text(format!("new {hash}"))
        }
        (Change::Changes, [changes @ .., last]) => {
            let last = format!("{last} {hash}");
            Detail::Items(changes.iter().cloned().chain([last]).collect())
        }
        _ => Detail::Text(version(&planned.host, &planned.system)),
    };
    let line = Line::new(mark, planned.host.as_str().into()).with(detail);
    let line = match planned.machine.as_ref().map(machine) {
        Some(items) if !items.is_empty() => line.with(Detail::Items(items)),
        _ => line,
    };
    match &planned.skipped {
        Some(error) => line.with(Detail::Text(skipped(error))),
        None => line,
    }
}

/// Returns why a host's machine is skipped, as its line and the run's result say it.
#[must_use]
pub fn skipped(error: &provider::Error) -> String {
    format!("machine skipped: {}", identity::Report::new(error))
}

/// Returns the items of a machine's `change`: what it does to the driver's object, but for a
/// creation, which the line says, then its differences.
fn machine(change: &provider::Change) -> Vec<String> {
    let action =
        (change.action != Action::Create).then(|| format!("{} `{}`", change.action, change.object));
    action
        .into_iter()
        .chain(change.differences.iter().cloned())
        .collect()
}

impl From<Change> for Mark {
    fn from(change: Change) -> Mark {
        match change {
            Change::New => Mark::New,
            Change::Changes => Mark::Change,
            Change::Removed => Mark::Remove,
            Change::Unchanged => Mark::Unchanged,
        }
    }
}

/// Returns `system`'s version as a line shows it: its store path's name and hash without the
/// `nixos-system-<host>-` or `darwin-system-` before the release, as `26.11 (11111111)`.
#[must_use]
pub fn version(host: &Name, system: &System) -> String {
    let short = system.store_path().short().to_string();
    let nixos = format!("nixos-system-{host}-");
    [nixos.as_str(), "darwin-system-"]
        .into_iter()
        .find_map(|prefix| short.strip_prefix(prefix))
        .unwrap_or(&short)
        .to_owned()
}
