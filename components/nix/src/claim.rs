//! Which derivation a builder claims next: a pure function of the declaration and the runs.
//!
//! A builder builds the derivations of its host's platform. It claims one by publishing
//! [`State::Building`] conditional on the run it read ([`Claim::expected`]), so of builders that
//! race for a derivation one claims it, and publishes the outcome conditional on its claim.
//!
//! A derivation is claimed where its key holds no run, and where it holds a [`State::Building`]
//! that is stale:
//!
//! - one by this builder's host, which a builder before a restart left, as one instance runs per
//!   host and it claims one derivation at a time: the builder takes it over first;
//! - one by a host the declaration no longer states;
//! - one older than [`STALE`]: a builder that stopped for good, or a build that long, is taken
//!   over, and the first outcome published wins.
//!
//! A derivation [`State::Built`] or [`State::Failed`] is not claimed: a failed build is not tried
//! again until its run is removed.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use locket::Record;
use locket::declaration::{Declaration, Source};
use locket::log::Expected;
use locket::nix::{Derivation, Run, State};

/// How long a claim holds without its outcome, after which any builder takes it over.
pub(crate) const STALE: Duration = Duration::from_hours(6);

/// A derivation to claim, and what its key's newest run must be for the claim to hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Claim {
    /// The derivation.
    pub(crate) derivation: Derivation,
    /// What its key's newest run must be.
    pub(crate) expected: Expected,
}

/// Returns each derivation `declaration` states, once, in the order of their paths: each host's
/// system and each component built from a derivation.
pub(crate) fn derivations(declaration: &Declaration) -> Vec<&Derivation> {
    let systems = declaration
        .hosts
        .values()
        .filter_map(|host| host.system.as_ref());
    let components =
        declaration
            .components
            .values()
            .filter_map(|component| match &component.source {
                Source::Derivation(derivation) => Some(derivation),
                Source::Blob(_) => None,
            });
    let mut seen = BTreeSet::new();
    let mut derivations: Vec<&Derivation> = systems
        .chain(components)
        .filter(|derivation| seen.insert(&derivation.path))
        .collect();
    derivations.sort_by(|a, b| a.path.cmp(&b.path));
    derivations
}

/// Returns the derivation the builder on `host` claims next, given the newest run of each
/// derivation by its path in `runs` and the time `now` in nanoseconds since the Unix epoch;
/// `None` where it claims none.
///
/// Its own stale claims come first, then the rest in the order of their paths.
pub(crate) fn next(
    declaration: &Declaration,
    host: &str,
    runs: &BTreeMap<String, Record<Run>>,
    now: u64,
) -> Option<Claim> {
    let platform = declaration.hosts.get(host)?.platform;
    let stale = |record: &Record<Run>, by: &str| {
        !declaration.hosts.contains_key(by)
            || now.saturating_sub(record.time) > STALE.as_nanos() as u64
    };
    let claims = derivations(declaration)
        .into_iter()
        .filter(|derivation| derivation.platform == platform);
    let claims = claims.filter_map(|derivation| {
        let record = runs.get(&derivation.path);
        let (own, expected) = match record.and_then(|record| Some((record, record.value.as_ref()?)))
        {
            None => (false, Expected::Absent),
            Some((
                record,
                Run {
                    state: State::Building { host: by },
                    ..
                },
            )) if by == host => (true, Expected::At(record.offset)),
            Some((
                record,
                Run {
                    state: State::Building { host: by },
                    ..
                },
            )) if stale(record, by) => (false, Expected::At(record.offset)),
            Some(_) => return None,
        };
        Some((
            !own,
            Claim {
                derivation: derivation.clone(),
                expected,
            },
        ))
    });
    claims
        .min_by_key(|(other, _)| *other)
        .map(|(_, claim)| claim)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use locket::declaration::{Component, Grants, Host, Hosts, Platform};
    use locket::{Blob, Hash, Principal};

    use super::*;

    const HOUR: u64 = 3_600_000_000_000;

    fn blob() -> Blob {
        Blob {
            hash: Hash([0; 32]),
            size: 1,
            media_type: locket::nix::EXPORT.to_owned(),
        }
    }

    fn derivation(name: &str, platform: Platform) -> Derivation {
        Derivation {
            path: format!("/nix/store/{}-{name}.drv", "0".repeat(32)),
            platform,
            closure: blob(),
        }
    }

    fn host(platform: Platform, system: Option<Derivation>) -> Host {
        Host {
            id: [0; 32],
            platform,
            system,
            machine: None,
        }
    }

    /// Returns a declaration of the builders `exeter` and `mac`, the host `york` whose system is
    /// `york`, `exeter` whose system is `exeter`, and the component `app` built from `app`.
    fn declaration() -> Declaration {
        let linux = Platform::X86_64Linux;
        let app = Component {
            source: Source::Derivation(derivation("app", linux)),
            world: Vec::new(),
            hosts: Hosts::Named(vec!["york".into()]),
            names: Vec::new(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 1 << 26,
        };
        Declaration {
            locket: "test".into(),
            hosts: BTreeMap::from([
                (
                    "exeter".into(),
                    host(linux, Some(derivation("exeter", linux))),
                ),
                (
                    "mac".into(),
                    host(
                        Platform::Aarch64Darwin,
                        Some(derivation("mac", Platform::Aarch64Darwin)),
                    ),
                ),
                ("york".into(), host(linux, Some(derivation("york", linux)))),
            ]),
            components: BTreeMap::from([("app".into(), app)]),
            issuers: Vec::new(),
        }
    }

    fn record(name: &str, offset: u64, time: u64, state: State) -> (String, Record<Run>) {
        let path = derivation(name, Platform::X86_64Linux).path;
        let run = Run {
            derivation: path.clone(),
            state,
        };
        let author = Principal::Host("exeter".into());
        (
            path.clone(),
            Record {
                offset,
                time,
                author,
                key: path,
                value: Some(run),
            },
        )
    }

    fn building(host: &str) -> State {
        State::Building { host: host.into() }
    }

    fn claimed(runs: &[(String, Record<Run>)], host: &str, now: u64) -> Option<(String, Expected)> {
        let runs: BTreeMap<_, _> = runs.iter().cloned().collect();
        let claim = next(&declaration(), host, &runs, now)?;
        let name = claim
            .derivation
            .path
            .rsplit_once('-')
            .map(|(_, name)| name.to_owned());
        Some((name.expect("a named derivation"), claim.expected))
    }

    // A builder claims the derivations of its platform that hold no run, in the order of their
    // paths, each where its key holds none; a builder of another platform claims its own.
    #[test]
    fn unclaimed_derivations_of_the_platform_are_claimed_in_order() {
        assert_eq!(
            claimed(&[], "exeter", HOUR),
            Some(("app.drv".into(), Expected::Absent))
        );
        let runs = [record(
            "app",
            4,
            HOUR,
            State::Failed {
                host: "exeter".into(),
                reason: "1".into(),
            },
        )];
        assert_eq!(
            claimed(&runs, "exeter", HOUR),
            Some(("exeter.drv".into(), Expected::Absent))
        );
        assert_eq!(
            claimed(&[], "mac", HOUR),
            Some(("mac.drv".into(), Expected::Absent))
        );
        assert_eq!(claimed(&[], "unknown", HOUR), None);
    }

    // A builder's own claim, left by a restart, is taken over before anything else; another
    // builder's claim is left while it is fresh.
    #[test]
    fn own_claim_is_taken_over_first() {
        let runs = [
            record("york", 7, HOUR, building("exeter")),
            record("app", 8, HOUR, building("york")),
        ];
        assert_eq!(
            claimed(&runs, "exeter", HOUR),
            Some(("york.drv".into(), Expected::At(7)))
        );
        let runs = [
            record("app", 8, HOUR, building("york")),
            record("exeter", 9, HOUR, building("york")),
        ];
        assert_eq!(
            claimed(&runs, "exeter", 2 * HOUR),
            Some(("york.drv".into(), Expected::Absent))
        );
    }

    // Another builder's claim is taken over once it is older than `STALE`, or once its host is
    // no longer declared.
    #[test]
    fn stale_claim_is_taken_over() {
        let all = |by: &str, time: u64| {
            ["app", "exeter", "york"].map(|name| record(name, 1, time, building(by)))
        };
        assert_eq!(claimed(&all("york", HOUR), "exeter", 2 * HOUR), None);
        assert_eq!(
            claimed(&all("york", HOUR), "exeter", 8 * HOUR),
            Some(("app.drv".into(), Expected::At(1)))
        );
        assert_eq!(
            claimed(&all("gone", HOUR), "exeter", HOUR),
            Some(("app.drv".into(), Expected::At(1)))
        );
    }

    // A built derivation is not claimed, nor is a failed one.
    #[test]
    fn finished_derivations_are_not_claimed() {
        let built = State::Built {
            outputs: BTreeMap::new(),
            closure: blob(),
            nars: Vec::new(),
            component: None,
        };
        let failed = State::Failed {
            host: "exeter".into(),
            reason: "exit 1".into(),
        };
        let runs = [
            record("app", 1, 0, built.clone()),
            record("exeter", 2, 0, failed),
            record("york", 3, 0, built),
        ];
        assert_eq!(claimed(&runs, "exeter", 100 * HOUR), None);
    }

    // Each derivation the declaration states is one candidate, however many name it.
    #[test]
    fn derivations_are_listed_once() {
        let mut declaration = declaration();
        let york = declaration.hosts["york"].clone();
        declaration.hosts.insert("leeds".into(), york);
        let paths: Vec<&str> = derivations(&declaration)
            .iter()
            .map(|d| d.path.as_str())
            .collect();
        assert_eq!(paths.len(), 4);
        assert!(paths.is_sorted());
    }
}
