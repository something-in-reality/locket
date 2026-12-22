//! The rules every simulation keeps, which [`each_seed`](crate::each_seed) checks once a test's
//! body returns ([`Invariant`]).
//!
//! The rules are read from what the simulation recorded: the lines each kernel output; the
//! database's certificates, as the operator reads them; and the serial each running kernel applies,
//! which the simulation samples as it waits ([`Applied`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use schema::Name;
use schema::database::Record;
use simulation::{Applied, Line};

/// A rule that every simulation keeps, whatever its test does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Invariant {
    /// No release component panicked: no host's kernel output a release component's panic.
    Unpanicked,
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

/// Returns a breach for each time a host's kernel applied a lower serial than one it applied
/// before, unless it lost its disk in between. `applied` is what each kernel was seen to apply,
/// in order.
pub(crate) fn backwards(applied: &BTreeMap<Name, Vec<Applied>>) -> Vec<Breach> {
    let mut breaches = Vec::new();
    for (host, applied) in applied {
        let mut highest = 0;
        for applied in applied {
            match applied {
                Applied::Declaration { serial, .. } => {
                    if *serial < highest {
                        breaches.push(Breach::Backwards {
                            host: host.clone(),
                            before: highest,
                            serial: *serial,
                        });
                    }
                    highest = highest.max(*serial);
                }
                Applied::Lost => highest = 0,
            }
        }
    }
    breaches
}

/// Returns a breach for each of `lines` in which a component of `release` panicked.
pub(crate) fn panicked(lines: Vec<Line>, release: &[Name]) -> Vec<Breach> {
    let panics = (lines.into_iter())
        .filter(|line| release.contains(&line.component) && line.line.contains("panicked at"));
    let breaches = panics.map(|line| Breach::Panicked {
        host: line.host,
        component: line.component,
        line: line.line,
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
            let author = format!("{:?}", record.by);
            authors.entry(hostname.clone()).or_default().insert(author);
        }
    }
    let shared = authors.into_iter().filter(|(_, authors)| authors.len() > 1);
    let breaches = shared.map(|(hostname, authors)| Breach::Authors { hostname, authors });
    breaches.collect()
}

#[cfg(test)]
mod tests {
    use schema::test::GUEST;

    use super::*;

    #[test]
    fn a_serial_goes_backwards_only_where_the_disk_was_not_lost() {
        let applied = |serial| Applied::Declaration {
            serial,
            database: GUEST,
        };
        let seen = |seen: &[Applied]| BTreeMap::from([(GUEST, seen.to_vec())]);
        let breach = Breach::Backwards {
            host: GUEST,
            before: 3,
            serial: 2,
        };
        let back = seen(&[applied(1), applied(3), applied(2)]);
        assert_eq!(backwards(&back), [breach]);
        let lost = seen(&[applied(3), Applied::Lost, applied(1), applied(2)]);
        assert_eq!(backwards(&lost), []);
    }
}
