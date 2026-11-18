//! The folds, one per topic: [`Newest`] for `declaration`, [`Deploys`] and
//! [`Statuses`]. Each extends idempotently: a record delivered twice folds as once.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Bootstrap, EndpointId, Host, Id};
use log::{Access, Offset, Record};
use nix::System;
use object::Closure;

use crate::record::{Declaration, Deploy, Status};
use crate::topology::Ids;

/// A topic folded to its newest record: the record of the highest offset.
///
/// # Examples
///
/// ```
/// use log::{Offset, Record};
/// use protocol::{Newest, Status};
///
/// let author = "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98".parse()?;
/// let system: nix::System = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-3-26.11"
///     .parse::<nix::StorePath>()?
///     .into();
/// let record = |offset: u64| Record {
///     offset: Offset::from(offset),
///     time: "2026-11-01T09:00:00Z".parse().unwrap(),
///     author,
///     payload: Status { system: system.clone(), result: Ok(()) },
/// };
/// let mut newest = Newest::default();
/// newest.extend([record(4), record(9), record(4)]);
/// assert_eq!(newest.get().map(|record| record.offset), Some(Offset::from(9)));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone)]
pub struct Newest<T>(Option<Record<T>>);

impl<T> Default for Newest<T> {
    fn default() -> Self {
        Newest(None)
    }
}

impl<T> Newest<T> {
    /// Returns the newest record, once the topic holds one.
    #[must_use]
    pub fn get(&self) -> Option<&Record<T>> {
        self.0.as_ref()
    }
}

impl<T> Extend<Record<T>> for Newest<T> {
    fn extend<I: IntoIterator<Item = Record<T>>>(&mut self, records: I) {
        for record in records {
            if self
                .0
                .as_ref()
                .is_none_or(|held| held.offset < record.offset)
            {
                self.0 = Some(record);
            }
        }
    }
}

impl Newest<Declaration> {
    /// Returns the log's access table of the newest declaration's topology, or of `bootstrap`
    /// before the log holds a declaration.
    #[must_use]
    pub fn access(&self, bootstrap: &Bootstrap) -> Access {
        self.ids(bootstrap).access()
    }

    /// Returns the endpoints the newest declaration's topology admits, or `bootstrap`'s before the
    /// log holds a declaration.
    #[must_use]
    pub fn admitted(&self, bootstrap: &Bootstrap) -> BTreeSet<EndpointId> {
        self.ids(bootstrap).admitted()
    }

    /// Returns the holders of blobs the newest declaration's topology names, or `bootstrap`'s
    /// object hosts before the log holds a declaration.
    #[must_use]
    pub fn holders(&self, bootstrap: &Bootstrap) -> BTreeSet<Id<Host>> {
        self.ids(bootstrap).holders()
    }

    /// Returns the ids of the newest declaration's topology, or of `bootstrap`.
    fn ids(&self, bootstrap: &Bootstrap) -> Ids {
        self.get().map_or_else(
            || Ids::from(bootstrap),
            |declaration| Ids::from(&declaration.payload.topology),
        )
    }
}

/// The `deploy` topic folded per host: the host's newest `Deploy`, its newest successful one, and
/// for each system a successful one named, the offset and closure of the newest that did.
///
/// A host's `Deploy`s order by their declaration's offset, then by their own: one naming an older
/// declaration than the one held for its host changes nothing.
#[derive(Debug, Clone, Default)]
pub struct Deploys(BTreeMap<Id<Host>, HostDeploys>);

/// One host's `Deploy`s, folded.
#[derive(Debug, Clone)]
struct HostDeploys {
    newest: Record<Deploy>,
    succeeded: Option<Record<Deploy>>,
    systems: BTreeMap<System, (Offset, Closure)>,
}

/// Returns the order of a host's `Deploy`s: by declaration, then by offset.
fn order(record: &Record<Deploy>) -> (Offset, Offset) {
    (record.payload.declaration, record.offset)
}

impl Deploys {
    /// Returns `host`'s newest `Deploy`: of its newest declaration, the newest record.
    #[must_use]
    pub fn get(&self, host: Id<Host>) -> Option<&Record<Deploy>> {
        self.0.get(&host).map(|deploys| &deploys.newest)
    }

    /// Returns `host`'s newest successful `Deploy`.
    pub(crate) fn succeeded(&self, host: Id<Host>) -> Option<&Record<Deploy>> {
        self.0.get(&host)?.succeeded.as_ref()
    }

    /// Returns the closure of `system`, which a successful `Deploy` for `host` named.
    pub(crate) fn closure(&self, host: Id<Host>, system: &System) -> Option<Closure> {
        self.deployed(host, system).map(|(_, closure)| closure)
    }

    /// Returns the offset and closure of `host`'s newest successful `Deploy` naming `system`.
    pub(crate) fn deployed(&self, host: Id<Host>, system: &System) -> Option<(Offset, Closure)> {
        self.0.get(&host)?.systems.get(system).copied()
    }
}

impl Extend<Record<Deploy>> for Deploys {
    fn extend<I: IntoIterator<Item = Record<Deploy>>>(&mut self, records: I) {
        for record in records {
            let host = record.payload.host;
            let deploys = match self.0.get_mut(&host) {
                Some(deploys) if order(&deploys.newest) > order(&record) => continue,
                Some(deploys) => deploys,
                None => self.0.entry(host).or_insert_with(|| HostDeploys {
                    newest: record.clone(),
                    succeeded: None,
                    systems: BTreeMap::new(),
                }),
            };
            if let Ok((system, closure)) = &record.payload.result {
                deploys
                    .systems
                    .insert(system.clone(), (record.offset, *closure));
                deploys.succeeded = Some(record.clone());
            }
            deploys.newest = record;
        }
    }
}

/// The `status` topic folded per host, by its author: the host's newest `Status`, its newest
/// successful one, and for each system it failed to switch to, the offset of its newest failed
/// `Status` naming it.
#[derive(Debug, Clone, Default)]
pub struct Statuses(BTreeMap<EndpointId, HostStatuses>);

/// One host's `Status`es, folded.
#[derive(Debug, Clone)]
struct HostStatuses {
    newest: Record<Status>,
    succeeded: Option<Record<Status>>,
    failed: BTreeMap<System, Offset>,
}

impl Statuses {
    /// Returns `host`'s newest `Status`.
    #[must_use]
    pub fn get(&self, host: Id<Host>) -> Option<&Record<Status>> {
        self.0
            .get(&EndpointId::from(host))
            .map(|statuses| &statuses.newest)
    }

    /// Returns `host`'s newest successful `Status`: the system it runs.
    pub(crate) fn succeeded(&self, host: Id<Host>) -> Option<&Record<Status>> {
        self.0.get(&EndpointId::from(host))?.succeeded.as_ref()
    }

    /// Returns the offset of `host`'s newest failed `Status` naming `system`.
    pub(crate) fn failed(&self, host: Id<Host>, system: &System) -> Option<Offset> {
        self.0
            .get(&EndpointId::from(host))?
            .failed
            .get(system)
            .copied()
    }
}

impl Extend<Record<Status>> for Statuses {
    fn extend<I: IntoIterator<Item = Record<Status>>>(&mut self, records: I) {
        for record in records {
            let statuses = self.0.entry(record.author).or_insert_with(|| HostStatuses {
                newest: record.clone(),
                succeeded: None,
                failed: BTreeMap::new(),
            });
            match &record.payload.result {
                Ok(()) => {
                    if statuses
                        .succeeded
                        .as_ref()
                        .is_none_or(|held| held.offset <= record.offset)
                    {
                        statuses.succeeded = Some(record.clone());
                    }
                }
                Err(_) => {
                    let failed = statuses
                        .failed
                        .entry(record.payload.system.clone())
                        .or_insert(record.offset);
                    *failed = (*failed).max(record.offset);
                }
            }
            if statuses.newest.offset <= record.offset {
                statuses.newest = record;
            }
        }
    }
}
