//! A host's system, and what `nixos` and `nix-darwin` share in switching a host to the one the
//! declaration states: the system a switch is to and the stage it has reached, the commands that
//! substitute a system, set the system profile and read what the host runs, and the host's
//! switches on `locket:switch@1`.
//!
//! A host switches to one system at a time: while its newest switch has not ended, a switch is
//! to that switch's system; once it has, to the system the newest declaration states
//! ([`target`]). A switch that has ended is not begun again for the same system. A substitution
//! never ends a switch ([`substitute`]). A switch to a system the host already runs is published
//! done at once ([`begin`]), so `locket:switch@1` holds the system each host runs.

use std::str::FromStr;

use locket::proc::proc::Command;
use locket::schema::Name;
use locket::schema::declaration::Declaration;
use locket::schema::nix::{Stage, StorePath, Switch};
use locket::{Cas, Topic};

use crate::proc::{self, command};
use crate::{Cache, Error, Result};

/// The system profile: the system the host boots.
pub const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the host runs, which activation writes.
pub const CURRENT: &str = "/run/current-system";

/// The program that resolves links.
pub const READLINK: &str = "readlink";

/// The program that sets a profile.
pub const NIX_ENV: &str = "nix-env";

/// Returns the system `declaration` states for `host`; `None` where it states none.
pub fn declared(declaration: &Declaration, host: &str) -> Option<StorePath> {
    declaration
        .hosts
        .get(host)
        .and_then(|host| host.system.clone())
}

/// Returns the system a switch is to, given the system `declared` and the host's newest switch
/// `last`: the newest switch's system while it has not ended, or else `declared`.
pub fn target<'a>(
    declared: Option<&'a StorePath>,
    last: Option<&'a Switch>,
) -> Option<&'a StorePath> {
    match last {
        Some(switch) if !matches!(switch.stage, Stage::Done(_)) => Some(&switch.system),
        _ => declared,
    }
}

/// Returns the stage of the host's switch to `target`, where its newest switch `last` is to it;
/// `None` where no switch to it has begun since the newest to another.
pub fn stage<'a>(target: &StorePath, last: Option<&'a Switch>) -> Option<&'a Stage> {
    last.filter(|switch| switch.system == *target)
        .map(|switch| &switch.stage)
}

/// Returns the stage a host publishes first of a switch to `target`, where `locket:switch@1`
/// holds none to it since the newest to another, and the host runs `current`: the switch's success
/// where it runs `target` already, and else `Substituting`.
pub fn begin(target: &StorePath, current: &StorePath) -> Stage {
    if current == target {
        Stage::Done(Ok(()))
    } else {
        Stage::Substituting
    }
}

/// Returns the command that substitutes `system` and its closure from `cache`, and from no other.
pub fn substitution(cache: Cache, system: &StorePath) -> Command {
    let head = ["build", "--no-link"].map(str::to_owned);
    proc::nix(
        head.into_iter()
            .chain(cache.substitute())
            .chain([system.to_string()]),
    )
}

/// Substitutes `system` and its closure from `cache`, and from no other.
///
/// # Errors
///
/// Returns [`Error::Unsubstituted`], which is transient: a substitution changes nothing of the
/// host, so a switch takes it again rather than ending.
pub async fn substitute(cache: Cache, system: &StorePath) -> Result<()> {
    let substituted = proc::output(substitution(cache, system)).await;
    substituted
        .map(drop)
        .map_err(|source| Error::Unsubstituted {
            system: system.clone(),
            source: Box::new(source),
        })
}

/// Returns the command that sets the system profile to `system`, which the store holds.
pub fn set_profile(system: &StorePath) -> Command {
    command(
        NIX_ENV,
        ["--profile", PROFILE, "--set", &system.0].map(str::to_owned),
    )
}

/// Returns the command that prints the system the host runs and the one its profile names, each
/// link resolved whole, one per line.
pub fn links() -> Command {
    command(READLINK, ["-f", CURRENT, PROFILE].map(str::to_owned))
}

/// The systems a host's links name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Links {
    /// The system the host runs: [`CURRENT`].
    pub current: StorePath,
    /// The system the profile names, which the host boots: [`PROFILE`].
    pub profile: StorePath,
}

impl FromStr for Links {
    type Err = Error;

    /// Parses what [`links`] prints.
    fn from_str(s: &str) -> Result<Links> {
        let invalid = || Error::Invalid {
            what: "links",
            value: s.to_owned(),
        };
        let mut lines = s.lines().map(StorePath::from_str);
        match (lines.next(), lines.next(), lines.next()) {
            (Some(Ok(current)), Some(Ok(profile)), None) => Ok(Links { current, profile }),
            _ => Err(invalid()),
        }
    }
}

impl Links {
    /// Reads the host's links.
    ///
    /// # Errors
    ///
    /// Returns the error of running [`links`], and [`Error::Invalid`] where it prints other than
    /// two store paths.
    pub async fn read() -> Result<Links> {
        String::from_utf8_lossy(&proc::output(links()).await?).parse()
    }
}

/// The host's newest switch as read, which the next switch published is conditional on.
#[derive(Debug)]
pub struct Switches {
    topic: Topic<Switch>,
    host: Name,
    cas: Cas<Switch>,
}

impl Switches {
    /// Reads the newest switch of `host`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] where the log cannot answer, or the component is not granted to
    /// read `locket:switch@1`.
    pub async fn read(host: &Name) -> Result<Switches> {
        let topic = Topic::<Switch>::open().await?;
        let cas = topic.cas(host).await?;
        Ok(Switches {
            topic,
            host: host.clone(),
            cas,
        })
    }

    /// Returns the host's newest switch; `None` where it has none.
    pub fn last(&self) -> Option<&Switch> {
        self.cas.current()
    }

    /// Publishes the switch to `system` at `stage`, where the host's newest switch is still the
    /// one read, and returns whether it was.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] where the log cannot take it: a store host is unreachable, or
    /// the component is not granted to produce `locket:switch@1`.
    pub async fn publish(self, system: &StorePath, stage: Stage) -> Result<bool> {
        let switch = Switch {
            host: self.host,
            system: system.clone(),
            stage,
        };
        Ok(self.topic.swap(self.cas, &switch).await?.is_ok())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use expect_test::expect;
    use locket::schema::declaration::{Host, Platform};

    use super::*;

    const OLD: &str = "/nix/store/22222222222222222222222222222222-nixos-system-york";
    const NEW: &str = "/nix/store/11111111111111111111111111111111-nixos-system-york";

    fn path(path: &str) -> StorePath {
        StorePath(path.into())
    }

    fn switch(system: &str, stage: Stage) -> Switch {
        Switch {
            host: Name::from_static("york"),
            system: path(system),
            stage,
        }
    }

    #[test]
    fn a_switch_is_to_the_unended_switch_s_system_or_else_the_declared_one() {
        let new = path(NEW);
        let declared = Some(&new);
        assert_eq!(target(declared, None), Some(&new));
        assert_eq!(target(None, None), None);
        let switching = switch(OLD, Stage::Switching);
        assert_eq!(target(declared, Some(&switching)), Some(&path(OLD)));
        let ended = switch(OLD, Stage::Done(Ok(())));
        assert_eq!(target(declared, Some(&ended)), Some(&new));
        assert_eq!(target(None, Some(&ended)), None);
    }

    #[test]
    fn the_stage_is_the_newest_switch_s_where_it_is_to_the_target() {
        let confirming = switch(NEW, Stage::Confirming);
        assert_eq!(
            stage(&path(NEW), Some(&confirming)),
            Some(&Stage::Confirming)
        );
        assert_eq!(stage(&path(OLD), Some(&confirming)), None);
        assert_eq!(stage(&path(NEW), None), None);
    }

    #[test]
    fn a_switch_begins_by_substituting_or_publishes_success_where_the_host_runs_the_system() {
        assert_eq!(begin(&path(NEW), &path(OLD)), Stage::Substituting);
        assert_eq!(begin(&path(NEW), &path(NEW)), Stage::Done(Ok(())));
    }

    #[test]
    fn the_declared_system_is_the_host_s_in_the_declaration() {
        let host = Host {
            id: iroh_base::SecretKey::from_bytes(&[0; 32])
                .public()
                .to_string()
                .parse()
                .expect("an endpoint id is a host's id"),
            platform: Platform::X86_64Linux,
            system: Some(path(NEW)),
            machine: None,
            network: BTreeMap::new(),
        };
        let declaration = Declaration {
            locket: Name::from_static("test"),
            serial: 1,
            hosts: BTreeMap::from([(Name::from_static("york"), host)]),
            stores: Vec::new(),
            edges: Vec::new(),
            components: BTreeMap::new(),
            topics: BTreeMap::new(),
        };
        assert_eq!(declared(&declaration, "york"), Some(path(NEW)));
        assert_eq!(declared(&declaration, "bath"), None);
    }

    #[test]
    fn the_links_are_the_running_system_then_the_profile_s() {
        let links: Links = format!("{NEW}\n{OLD}\n").parse().expect("two store paths");
        assert_eq!(
            links,
            Links {
                current: path(NEW),
                profile: path(OLD)
            }
        );
        for invalid in [
            "",
            NEW,
            "current\nprofile\n",
            &format!("{NEW}\n{OLD}\n{OLD}\n"),
        ] {
            assert!(
                matches!(invalid.parse::<Links>(), Err(Error::Invalid { .. })),
                "{invalid}"
            );
        }
    }

    #[test]
    fn a_system_is_substituted_from_the_cache_alone() {
        let command = substitution(Cache::new(5000), &path(NEW));
        assert_eq!(command.program, proc::NIX);
        expect![[r#"
            [
                "--extra-experimental-features",
                "nix-command",
                "--log-format",
                "internal-json",
                "build",
                "--no-link",
                "--substituters",
                "http://127.0.0.1:5000?trusted=1",
                "--option",
                "narinfo-cache-positive-ttl",
                "0",
                "--option",
                "narinfo-cache-negative-ttl",
                "0",
                "/nix/store/11111111111111111111111111111111-nixos-system-york",
            ]
        "#]]
        .assert_debug_eq(&command.arguments);
    }

    #[test]
    fn the_profile_is_set_by_nix_env_and_the_links_read_by_readlink() {
        let set = set_profile(&path(NEW));
        assert_eq!(set.program, NIX_ENV);
        expect![[r#"
            [
                "--profile",
                "/nix/var/nix/profiles/system",
                "--set",
                "/nix/store/11111111111111111111111111111111-nixos-system-york",
            ]
        "#]]
        .assert_debug_eq(&set.arguments);
        let links = links();
        assert_eq!(links.program, READLINK);
        expect![[r#"
            [
                "-f",
                "/run/current-system",
                "/nix/var/nix/profiles/system",
            ]
        "#]]
        .assert_debug_eq(&links.arguments);
    }
}
