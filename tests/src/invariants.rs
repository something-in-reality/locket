//! The rules every simulation keeps, which [`each_seed`](crate::each_seed) checks once a test's
//! body returns ([`Invariant`]).
//!
//! The rules are read from what the simulation recorded: the database's diagnostics, switches and
//! certificates, as the operator reads them; the activations of each machine; the serial each
//! running kernel applies, which the simulation samples as it waits ([`Applied`]); and the log
//! each running member of the database stores.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use database::Log;
use schema::database::{Offset, Record};
use schema::kernel::{Diagnostic, State};
use schema::nix::{StorePath, Switch};
use schema::{Name, Principal, Site};
use simulation::Applied;

/// A rule that every simulation keeps, whatever its test does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Invariant {
    /// No release component panicked: no host's diagnostics contain a release component's panic.
    Unpanicked,
    /// A host activates the system of a serial at most once. An activation belongs to the serial
    /// of the host's newest switch event when it happens, by the primary's time, so it is checked
    /// where every primary's wall clock reads the same.
    ActivatedOnce,
    /// Each hostname's certificate has one author.
    OneAuthor,
    /// No host's serial goes backwards: no running kernel applies a declaration older than one it
    /// applied before, unless its disk was lost.
    SerialsRise,
    /// Each follower that follows holds a prefix of its primary's log: no offset after the
    /// primary's last, the primary's epochs to its last offset, and the primary's event at each
    /// offset where both keep one. A follower follows once it stores a page of the primary's
    /// events, and is running until it loses the primary or is refused.
    Prefix,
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
    /// The log of `follower`, which follows, differs from the log of `primary` at `offset`.
    Forked {
        follower: Name,
        primary: Name,
        offset: Offset,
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
            Breach::Forked { .. } => Invariant::Prefix,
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
            Breach::Forked {
                follower,
                primary,
                offset,
            } => write!(
                f,
                "the log of `{follower}` differs from the log of `{primary}` at offset {offset}"
            ),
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

/// Returns each host that a declaration of `applied` makes the primary, and so stamps the times
/// of the events it appends.
pub(crate) fn primaries(applied: &BTreeMap<Name, Vec<Applied>>) -> BTreeSet<Name> {
    let applied = applied.values().flatten();
    let primaries = applied.filter_map(|applied| match applied {
        Applied::Declaration { primary, .. } => Some(primary.clone()),
        Applied::Lost => None,
    });
    primaries.collect()
}

/// Returns a breach for each log of `followers`, the members that the declaration makes
/// followers of `primary`, whose log `primary` stores, that is not a prefix of the primary's
/// while the follower follows: while it is running. The followers' logs are read before the
/// primary's, which only grows.
pub(crate) fn forks(followers: &BTreeMap<Name, Log>, primary: (&Name, &Log)) -> Vec<Breach> {
    let (name, own) = primary;
    let following =
        (followers.iter()).filter(|(_, log)| log.follower && log.state == State::Running);
    let forked = following.filter_map(|(follower, log)| {
        let offset = fork(log, own)?;
        Some(Breach::Forked {
            follower: follower.clone(),
            primary: name.clone(),
            offset,
        })
    });
    forked.collect()
}

/// Returns the first offset at which `log` is not a prefix of `primary`, by offset and epoch:
/// its last offset if that is after the primary's, the first offset of an epoch the two do not
/// share, or the offset of an event the two keep and that differs.
fn fork(log: &Log, primary: &Log) -> Option<Offset> {
    if log.offset > primary.offset {
        return Some(log.offset);
    }
    let shared = (primary.epochs.iter()).filter(|(first, _)| *first <= log.offset);
    let unlike = log
        .epochs
        .iter()
        .zip(shared.clone())
        .find(|(own, other)| own != other);
    if let Some(((first, _), (other, _))) = unlike {
        return Some((*first).min(*other));
    }
    if log.epochs.len() != shared.count() {
        return Some(log.offset);
    }
    let kept: BTreeMap<Offset, &Record> = (primary.events.iter())
        .map(|record| (record.offset, record))
        .collect();
    let differs = (log.events.iter()).find(|record| {
        kept.get(&record.offset)
            .is_some_and(|other| other != record)
    });
    differs.map(|record| record.offset)
}

/// Returns a breach for each line of `diagnostics` in which a component of `release` panicked.
pub(crate) fn panicked(diagnostics: &[Record], release: &[Name]) -> Vec<Breach> {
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
    let panics = lines
        .filter(|(_, line)| release.contains(&line.component) && line.line.contains("panicked at"));
    let breaches = panics.map(|(host, line)| Breach::Panicked {
        host,
        component: line.component,
        line: line.line,
    });
    breaches.collect()
}

/// Returns a breach for each host and serial whose system the host activated more than once.
/// `switches` are the records of the switch topic, in order, timed by a primary whose wall clock
/// is `skew` milliseconds ahead of the simulation's, or behind it where negative; and
/// `activations` each host's activations with the simulation's time of each. An activation
/// belongs to the serial of the host's newest switch event at its time, and counts only if it
/// activates that serial's system: a restore of the previous system is not the serial's
/// activation.
pub(crate) fn activated_twice(
    switches: &[Record],
    activations: &BTreeMap<Name, Vec<(Duration, StorePath)>>,
    skew: i64,
) -> Vec<Breach> {
    let switches: Vec<(i128, Switch)> = (switches.iter().cloned())
        .filter_map(|record| {
            let time = i128::from(record.time) - i128::from(skew);
            Some((time, record.decode::<Switch>().ok()?.value?))
        })
        .collect();
    let mut counts: BTreeMap<(Name, u64, StorePath), usize> = BTreeMap::new();
    for (host, activations) in activations {
        for (time, system) in activations {
            let millis = i128::try_from(time.as_millis()).unwrap_or(i128::MAX);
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

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::Event as _;
    use schema::nix::Stage;
    use schema::test::{GUEST, path};

    use super::*;

    /// Returns the record at `offset`, timed at `time` milliseconds, of `guest`'s switch to
    /// `system-new` at `serial`.
    fn switching(offset: u64, time: u64, serial: u64) -> Record {
        let switch = Switch {
            host: GUEST,
            serial,
            system: Some(path("system-new")),
            stage: Stage::Switching,
        };
        Record {
            topic: Switch::TOPIC,
            offset: Offset::from(offset),
            key: Some(GUEST.to_string()),
            value: Some(schema::encode(&switch)),
            body: None,
            author: Principal::Operator,
            time,
        }
    }

    #[test]
    fn a_serial_goes_backwards_only_where_the_disk_was_not_lost() {
        let applied = |serial| Applied::Declaration {
            serial,
            primary: GUEST,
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

    #[test]
    fn an_activation_belongs_to_the_newest_switch_by_the_primarys_clock() {
        // The primary's clock is a minute behind: serial 1 switches at 100 s of the simulation's
        // time and serial 2 at 130 s, and the host activates a second after each.
        let behind = -60_000;
        let switches = [switching(1, 40_000, 1), switching(2, 70_000, 2)];
        let at = |seconds| (Duration::from_secs(seconds), path("system-new"));
        let activations = BTreeMap::from([(GUEST, vec![at(101), at(131)])]);
        assert_eq!(activated_twice(&switches, &activations, behind), []);
        assert_matches!(
            activated_twice(&switches, &activations, 0).as_slice(),
            [Breach::Activated {
                serial: 2,
                times: 2,
                ..
            }]
        );
    }
}
