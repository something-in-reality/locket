//! [`Plan`]: what a declaration changes against what a run observed, decided purely, and what
//! `diff` prints of it.

use std::collections::BTreeMap;

use control::{Change, Declaration, fold::Ref};
use identity::{Host, Id, Name};
use log::Record;
use nix::System;
use provider::Driver;

use crate::evaluate::Declared;
use crate::observe::{Machine, Observed};
use crate::provide::Provided;
use crate::render::{self, Count, Detail, Heading, Layout, Line, Mark, Section};
use crate::{Linked, Refusal};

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPlan {
    /// The host.
    pub host: Name,
    /// Its id.
    pub id: Id<Host>,
    /// How its system changes from the log's newest `Declaration`.
    pub change: Change,
    /// Its system: the declared one, or the held one of a removed host.
    pub system: System,
    /// Its machine as observed, `None` where its observation failed or it is removed.
    pub machine: Option<Machine>,
    /// What differs from the held system's configuration, where this machine holds it.
    pub changes: Vec<String>,
}

/// What a declaration changes: each host's system and machine against the log's newest
/// `Declaration`, the hosts that reboot into theirs, and what `diff` notes beside them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The locket's name.
    pub locket: Name,
    /// What the plan is read against.
    pub against: Against,
    /// Each host, in the order of their names; a removed host after the declared ones.
    pub hosts: Vec<HostPlan>,
    /// The hosts that reboot into their new systems.
    pub reboots: Vec<Name>,
    /// What `diff` notes beside the plan.
    pub notes: Vec<String>,
}

/// Returns each host's driver of `linked`, by the kind of its machine.
///
/// # Errors
///
/// [`Refusal::Unmade`] for a host whose kind no linked driver makes, naming the feature that
/// links one.
pub fn drivers<'a>(
    declared: &Declared,
    linked: &Linked<'a>,
) -> Result<BTreeMap<Name, &'a dyn Driver>, Refusal> {
    let drivers = declared.hosts.iter().map(|(name, host)| {
        let driver = linked.driver(&host.kind).ok_or_else(|| Refusal::Unmade {
            host: name.clone(),
            kind: host.kind.clone(),
            feature: linked.feature_making(&host.kind),
        })?;
        Ok((name.clone(), driver))
    });
    drivers.collect()
}

impl Plan {
    /// Returns the plan of `declared` against `observed`, with `provided`'s plans of the
    /// providers `linked`.
    ///
    /// # Errors
    ///
    /// - [`Refusal::Unmet`] if every provider planned and a requirement none satisfies remains.
    /// - [`Refusal::Relay`] if the declared relay differs from the newest `Declaration`'s.
    /// - [`Refusal::Declaration`] if the newest `Declaration` refuses the topology
    ///   ([`Ref::kept`]).
    pub fn new(
        declared: &Declared,
        observed: &Observed,
        provided: &Provided<'_>,
        linked: &Linked<'_>,
    ) -> Result<Plan, Refusal> {
        if let Some(plans) = provided.planned() {
            let requirements = declared.required.unmet(plans);
            if !requirements.is_empty() {
                return Err(Refusal::Unmet {
                    requirements,
                    feature: linked.feature_providing(),
                });
            }
        }
        let folds = observed.log.as_ref().map(|folds| folds.borrow());
        Plan::against(declared, observed, folds.as_ref())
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
                    "host `{name}` reboots into its new system, whose filesystems change; \
                     `deploy` asks first, with `--yes` too, unless given `--reboot`"
                ));
            }
            let machine = observed
                .machines
                .get(name)
                .and_then(|machine| machine.as_ref().ok());
            hosts.push(HostPlan {
                host: name.clone(),
                id: host.id,
                change,
                system,
                machine: machine.cloned(),
                changes,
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
                    changes: Vec::new(),
                })
            })
        });
        hosts.extend(removed);
        Ok(Plan {
            locket: declared.locket.clone(),
            against,
            hosts,
            reboots,
            notes,
        })
    }

    /// Returns whether the plan changes a host's system or machine.
    #[must_use]
    pub fn changes(&self) -> bool {
        self.hosts
            .iter()
            .any(|planned| line(planned).mark != Mark::Unchanged)
    }

    /// Returns the hosts whose machines are absent, which `deploy` creates.
    #[must_use]
    pub fn absent(&self) -> Vec<Name> {
        let absent = self
            .hosts
            .iter()
            .filter(|planned| planned.machine == Some(Machine::Absent));
        absent.map(|planned| planned.host.clone()).collect()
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
        let lines: Vec<Line> = self.hosts.iter().map(line).collect();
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

/// Returns the line of `planned`: a host whose machine is absent new with its kind, a new host
/// new, a changed one its changes, and each host its system's version; the short hash last.
#[must_use]
pub fn line(planned: &HostPlan) -> Line {
    let hash = planned.system.store_path().short().to_string();
    let hash = hash
        .rsplit_once(' ')
        .map_or(hash.as_str(), |(_, hash)| hash);
    let absent = planned.machine == Some(Machine::Absent);
    let differences = match &planned.machine {
        Some(Machine::Made(machine)) => machine.differences.as_slice(),
        _ => &[],
    };
    let mark = match planned.change {
        _ if absent => Mark::New,
        Change::Unchanged if !differences.is_empty() => Mark::Change,
        change => Mark::from(change),
    };
    let detail = match (planned.change, planned.changes.as_slice()) {
        _ if absent => Detail::Text(format!("new machine {hash}")),
        (Change::New, _) => Detail::Text(format!("new {hash}")),
        (Change::Changes, [changes @ .., last]) => {
            let last = format!("{last} {hash}");
            Detail::Items(changes.iter().cloned().chain([last]).collect())
        }
        _ => Detail::Text(version(&planned.host, &planned.system)),
    };
    let line = Line::new(mark, planned.host.as_str().into()).with(detail);
    match differences {
        [] => line,
        differences => line.with(Detail::Items(differences.to_vec())),
    }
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
