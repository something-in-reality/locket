//! The rules every simulation keeps, which [`each_seed`](crate::each_seed) checks once a test's
//! body returns ([`Invariant`]). A test that breaks one on purpose names it with
//! [`Sim::breaks`](crate::Sim::breaks).
//!
//! The rules are read from what the simulation recorded: the database's diagnostics, switches and
//! certificates, as the operator reads them; the activations of each machine; and the serial each
//! running kernel applies, which the simulation samples as it waits ([`Serials`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use parking_lot::Mutex;
use schema::database::Record;
use schema::kernel::Diagnostic;
use schema::nix::{StorePath, Switch};
use schema::{Name, Principal, Site};

/// A rule that every simulation keeps, whatever its test does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Invariant {
    /// No release component panicked: no host's diagnostics contain a release component's panic.
    Unpanicked,
    /// A host activates the system of a serial at most once. An activation belongs to the serial
    /// of the host's newest switch event when it happens.
    ActivatedOnce,
    /// Each hostname's certificate has one author.
    OneAuthor,
    /// No host's serial goes backwards: no running kernel applies a declaration older than one it
    /// applied before, unless its disk was lost.
    SerialsRise,
}

/// A breach of an [`Invariant`], as found once a test's body returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Breach {
    /// The release component `component` on `host` panicked with `line`.
    Panicked {
        host: Name,
        component: Name,
        line: String,
    },
    /// `host` activated `system`, the system of `serial`, `times` times.
    Activated {
        host: Name,
        serial: u64,
        system: StorePath,
        times: usize,
    },
    /// The certificate of `hostname` was written by each of `authors`.
    Authors {
        hostname: String,
        authors: BTreeSet<String>,
    },
    /// `host` applied `serial` after it had applied `before`.
    Backwards {
        host: Name,
        before: u64,
        serial: u64,
    },
}

impl Breach {
    /// Returns the invariant the breach breaks.
    pub(crate) fn invariant(&self) -> Invariant {
        match self {
            Breach::Panicked { .. } => Invariant::Unpanicked,
            Breach::Activated { .. } => Invariant::ActivatedOnce,
            Breach::Authors { .. } => Invariant::OneAuthor,
            Breach::Backwards { .. } => Invariant::SerialsRise,
        }
    }
}

impl fmt::Display for Breach {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Breach::Panicked {
                host,
                component,
                line,
            } => write!(f, "`{component}` on `{host}` panicked: {line}"),
            Breach::Activated {
                host,
                serial,
                system,
                times,
            } => write!(
                f,
                "`{host}` activated `{system}` of serial {serial} {times} times"
            ),
            Breach::Authors { hostname, authors } => {
                write!(f, "the certificate of `{hostname}` has authors {authors:?}")
            }
            Breach::Backwards {
                host,
                before,
                serial,
            } => write!(f, "`{host}` applied serial {serial} after serial {before}"),
        }
    }
}

/// The highest serial each host's kernel has been seen to apply, and each time one applied a
/// lower serial than that.
#[derive(Debug, Default)]
pub(crate) struct Serials {
    highest: Mutex<BTreeMap<Name, u64>>,
    backwards: Mutex<Vec<Breach>>,
}

impl Serials {
    /// Records that the kernel of `host` applies `serial`, if it applies one.
    pub(crate) fn seen(&self, host: &Name, serial: Option<u64>) {
        let Some(serial) = serial else {
            return;
        };
        let mut highest = self.highest.lock();
        let before = highest.entry(host.clone()).or_insert(serial);
        if serial < *before {
            self.backwards.lock().push(Breach::Backwards {
                host: host.clone(),
                before: *before,
                serial,
            });
        }
        *before = (*before).max(serial);
    }

    /// Forgets the serials of `host`, whose disk was lost: it starts again with no declaration.
    pub(crate) fn forget(&self, host: &Name) {
        self.highest.lock().remove(host);
    }

    /// Returns each time a host applied a lower serial than one it applied before.
    pub(crate) fn backwards(&self) -> Vec<Breach> {
        self.backwards.lock().clone()
    }
}

/// Returns a breach for each line of `diagnostics` in which a component of `release` panicked.
pub(crate) fn panicked(diagnostics: &[Record], release: &[String]) -> Vec<Breach> {
    let lines = diagnostics.iter().filter_map(|record| {
        let Principal::Component(author) = &record.author else {
            return None;
        };
        let Site::Host(host) = &author.site else {
            return None;
        };
        let line = record.clone().decode::<Diagnostic>().ok()?.value?;
        Some((host.clone(), line))
    });
    let panics = lines.filter(|(_, line)| {
        release.iter().any(|name| name == line.component.as_str())
            && line.line.contains("panicked at")
    });
    let breaches = panics.map(|(host, line)| Breach::Panicked {
        host,
        component: line.component,
        line: line.line,
    });
    breaches.collect()
}

/// Returns a breach for each host and serial whose system the host activated more than once.
/// `switches` are the records of the switch topic, in order, and `activations` each host's
/// activations with the wall clock's time of each. An activation belongs to the serial of the
/// host's newest switch event at its time, and counts only if it activates that serial's system:
/// a restore of the previous system is not the serial's activation.
pub(crate) fn activated_twice(
    switches: &[Record],
    activations: &BTreeMap<Name, Vec<(Duration, StorePath)>>,
) -> Vec<Breach> {
    let switches: Vec<(u64, Switch)> = (switches.iter().cloned())
        .filter_map(|record| Some((record.time, record.decode::<Switch>().ok()?.value?)))
        .collect();
    let mut counts: BTreeMap<(Name, u64, StorePath), usize> = BTreeMap::new();
    for (host, activations) in activations {
        for (time, system) in activations {
            let millis = u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
            let newest =
                (switches.iter().rev()).find(|(at, switch)| switch.host == *host && *at <= millis);
            let Some((_, switch)) = newest else {
                continue;
            };
            if switch.system.as_ref() == Some(system) {
                let key = (host.clone(), switch.serial, system.clone());
                *counts.entry(key).or_default() += 1;
            }
        }
    }
    let twice = counts.into_iter().filter(|(_, times)| *times > 1);
    let breaches = twice.map(|((host, serial, system), times)| Breach::Activated {
        host,
        serial,
        system,
        times,
    });
    breaches.collect()
}

/// Returns a breach for each hostname whose certificates in `certificates`, the records of the
/// certificate topic, have more than one author. A removal, which the database appends as a
/// certificate expires, has no author of a certificate.
pub(crate) fn authors(certificates: &[Record]) -> Vec<Breach> {
    let mut authors: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let written = certificates.iter().filter(|record| record.value.is_some());
    for record in written {
        if let Some(hostname) = &record.key {
            let author = format!("{:?}", record.author);
            authors.entry(hostname.clone()).or_default().insert(author);
        }
    }
    let shared = authors.into_iter().filter(|(_, authors)| authors.len() > 1);
    let breaches = shared.map(|(hostname, authors)| Breach::Authors { hostname, authors });
    breaches.collect()
}
