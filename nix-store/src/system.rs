//! What `nixos` and `nix-darwin` share in switching a host to the declaration: what a switch is
//! toward and the stage it has reached, the commands that set the system profile and read what
//! the host runs, the host's apps rooted, and the host's switches on `locket:switch@3`.
//!
//! A switch is of a declaration's serial. A switch of an older serial that has fetched and not
//! ended is finished first, as it changes the host; otherwise what is due of the declaration's
//! serial is [`due`]'s: a switch of this serial that ended stands, held or rejected, until a
//! declaration of a newer serial. A switch begins `Fetching`: the host fetches what the
//! declaration places on it ([`Declaration::holds`]) and roots its apps ([`APPS`]), then switches
//! to its system where the declaration states one it does not run.

use std::str::FromStr;

use locket::proc::proc::Command;
use locket::schema::Name;
use locket::schema::declaration::Declaration;
use locket::schema::nix::{Due, Stage, StorePath, Switch, due};
use locket::{Cas, Topic};

use crate::proc::{self, command};
use crate::store;
use crate::{Error, Result};

/// The system profile: the system the host boots.
pub const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the host runs, which activation writes.
pub const CURRENT: &str = "/run/current-system";

/// The program that resolves links.
pub const READLINK: &str = "readlink";

/// The program that sets a profile.
pub const NIX_ENV: &str = "nix-env";

/// The prefix of the links of [`store::ROOTS`] that root a host's apps.
pub const APPS: &str = "app";

/// What a host's switch is toward: a declaration's serial, and the system it states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The serial.
    pub serial: u64,
    /// The system; `None` where the declaration states none, and the host runs its image.
    pub system: Option<StorePath>,
}

/// Returns what `host` switches toward, given `declaration`, the host's newest switch `last`,
/// and `links`, the systems the host runs and boots: an older switch past its fetch that has not
/// ended; else the declaration, where a switch of its serial is due, or where one ended `Ok` and
/// the host neither runs nor boots its system, as a machine made again runs its image. `None`
/// where none is.
pub fn target(
    declaration: &Declaration,
    host: &str,
    last: Option<&Switch>,
    links: &Links,
) -> Option<Target> {
    if let Some(last) = last.filter(|last| last.serial < declaration.serial && changing(last)) {
        return Some(Target {
            serial: last.serial,
            system: last.system.clone(),
        });
    }
    let target = Target {
        serial: declaration.serial,
        system: declaration
            .hosts
            .get(host)
            .and_then(|host| host.system.as_ref())
            .map(|built| built.path.clone()),
    };
    match due(declaration.serial, last.map(Switch::attempt)) {
        Due::Done if !undone(&target, last, links) => None,
        Due::Done | Due::Begin | Due::Resume => Some(target),
    }
}

/// Returns whether `last` ended `Ok` toward `target`'s serial while the host neither runs nor
/// boots `target`'s system: its switch is to be taken again.
fn undone(target: &Target, last: Option<&Switch>, links: &Links) -> bool {
    let ended = last.is_some_and(|last| {
        last.serial == target.serial && matches!(last.stage, Stage::Done(Ok(())))
    });
    let held = |system: &StorePath| links.current == *system || links.profile == *system;
    ended && target.system.as_ref().is_some_and(|system| !held(system))
}

/// Returns whether `switch` has changed what the host runs or boots and has not ended.
fn changing(switch: &Switch) -> bool {
    matches!(
        switch.stage,
        Stage::Switching | Stage::Rebooting { .. } | Stage::Confirming
    )
}

/// Returns the stage of the host's switch toward `target`, where its newest switch `last` is of
/// its serial and is not to be taken again ([`target`]); `None` where none has begun.
pub fn stage<'a>(target: &Target, last: Option<&'a Switch>, links: &Links) -> Option<&'a Stage> {
    if undone(target, last, links) {
        return None;
    }
    last.filter(|switch| switch.serial == target.serial)
        .map(|switch| &switch.stage)
}

/// Fetches what `declaration` places on `host`, as [`store::fetch`] does, and roots each of its
/// apps under [`APPS`], each other app's link removed.
///
/// # Errors
///
/// As [`store::fetch`] and [`store::keep`].
pub async fn fetch(declaration: &Declaration, host: &str) -> Result<()> {
    let held: Vec<StorePath> = declaration
        .holds(host)
        .map(|built| built.path.clone())
        .collect();
    store::fetch(&held).await?;
    let apps: Vec<StorePath> = declaration
        .components
        .values()
        .filter(|component| component.runs_on(host))
        .filter_map(|component| component.built())
        .map(|built| built.path.clone())
        .collect();
    store::keep(APPS, &apps).await
}

/// Takes the next step of the switch toward `target`, which states no system, at `stage` of
/// `switches`: begins it `Fetching`, then fetches what `declaration` places on `host` and
/// publishes its end. Returns whether it took a step; none once the switch has ended.
///
/// # Errors
///
/// Returns a transient failure of the fetch, which leaves the switch `Fetching`, and the error of
/// publishing.
pub async fn imaged(
    declaration: &Declaration,
    host: &str,
    target: &Target,
    stage: Option<&Stage>,
    switches: Switches,
) -> Result<bool> {
    let stage = match stage {
        Some(Stage::Done(_)) => return Ok(false),
        None => Stage::Fetching,
        Some(_) => match fetch(declaration, host).await {
            Ok(()) => Stage::Done(Ok(())),
            Err(error) if error.is_transient() => return Err(error),
            Err(error) => Stage::Done(Err(error.into())),
        },
    };
    switches.publish(target, stage).await?;
    Ok(true)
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
    /// read `locket:switch@3`.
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

    /// Publishes the switch toward `target` at `stage`, where the host's newest switch is still
    /// the one read, and returns whether it was.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] where the log cannot take it: a store host is unreachable, or
    /// the component is not granted to produce `locket:switch@3`.
    pub async fn publish(self, target: &Target, stage: Stage) -> Result<bool> {
        let switch = Switch {
            host: self.host,
            serial: target.serial,
            system: target.system.clone(),
            stage,
        };
        Ok(self.topic.swap(self.cas, &switch).await?.is_ok())
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::declaration::Platform;
    use locket::schema::nix::SwitchError;
    use schema_test::test::{GUEST, built, declaration, path};

    use super::*;

    fn switch(serial: u64, system: &StorePath, stage: Stage) -> Switch {
        Switch {
            host: GUEST,
            serial,
            system: Some(system.clone()),
            stage,
        }
    }

    fn toward(serial: u64, system: &StorePath) -> Option<Target> {
        Some(Target {
            serial,
            system: Some(system.clone()),
        })
    }

    // A switch is toward the declaration where none of its serial ended, and an older switch
    // that changes the host is finished first.
    #[test]
    fn a_switch_is_toward_the_declaration_once_and_an_older_one_changing_the_host_first() {
        let declaration = Declaration {
            serial: 3,
            ..declaration()
        };
        let new = declaration.hosts[&GUEST]
            .system
            .clone()
            .expect("a system")
            .path;
        let old = built("system-guest-0", Platform::Aarch64Linux).path;
        let links = Links {
            current: new.clone(),
            profile: new.clone(),
        };
        let guest = |last: Switch| target(&declaration, GUEST.as_str(), Some(&last), &links);
        assert_eq!(
            target(&declaration, GUEST.as_str(), None, &links),
            toward(3, &new)
        );
        assert_eq!(guest(switch(2, &old, Stage::Fetching)), toward(3, &new));
        assert_eq!(guest(switch(2, &old, Stage::Switching)), toward(2, &old));
        assert_eq!(
            guest(switch(3, &new, Stage::Done(Err(SwitchError::Unconfirmed)))),
            None
        );
        assert_eq!(guest(switch(3, &new, Stage::Confirming)), toward(3, &new));
        let absent = target(&declaration, "absent", None, &links);
        assert_eq!(
            absent,
            Some(Target {
                serial: 3,
                system: None
            })
        );
    }

    // A switch that ended `Ok` is taken again where the host neither runs nor boots its system,
    // as a machine made again runs its image; one whose host boots it is not.
    #[test]
    fn a_switch_that_ended_is_taken_again_where_the_host_neither_runs_nor_boots_its_system() {
        let declaration = Declaration {
            serial: 3,
            ..declaration()
        };
        let new = declaration.hosts[&GUEST]
            .system
            .clone()
            .expect("a system")
            .path;
        let image = path("system-guest-0");
        let done = switch(3, &new, Stage::Done(Ok(())));
        let made = Links {
            current: image.clone(),
            profile: image.clone(),
        };
        let again = target(&declaration, GUEST.as_str(), Some(&done), &made);
        assert_eq!(again, toward(3, &new));
        let again = again.expect("a target");
        assert_eq!(stage(&again, Some(&done), &made), None);
        let fell_back = Links {
            current: image,
            profile: new.clone(),
        };
        assert_eq!(
            target(&declaration, GUEST.as_str(), Some(&done), &fell_back),
            None
        );
    }

    #[test]
    fn the_stage_is_the_newest_switch_s_where_it_is_of_the_target_s_serial() {
        let new = path("system-guest-1");
        let links = Links {
            current: new.clone(),
            profile: new.clone(),
        };
        let confirming = switch(3, &new, Stage::Confirming);
        let target = toward(3, &new).expect("a target");
        assert_eq!(
            stage(&target, Some(&confirming), &links),
            Some(&Stage::Confirming)
        );
        let older = toward(2, &new).expect("a target");
        assert_eq!(stage(&older, Some(&confirming), &links), None);
        assert_eq!(stage(&target, None, &links), None);
    }

    #[test]
    fn the_links_are_the_running_system_then_the_profile_s() {
        let (new, old) = (path("system-guest-1"), path("system-guest-0"));
        let links: Links = format!("{new}\n{old}\n").parse().expect("two store paths");
        assert_eq!(
            links,
            Links {
                current: new.clone(),
                profile: old.clone()
            }
        );
        for invalid in [
            String::new(),
            new.to_string(),
            "current\nprofile\n".to_owned(),
            format!("{new}\n{old}\n{old}\n"),
        ] {
            assert!(
                matches!(invalid.parse::<Links>(), Err(Error::Invalid { .. })),
                "{invalid}"
            );
        }
    }

    #[test]
    fn the_profile_is_set_by_nix_env_and_the_links_read_by_readlink() {
        let new = path("system-guest-1");
        let set = set_profile(&new);
        assert_eq!(set.program, NIX_ENV);
        assert_eq!(
            set.arguments,
            ["--profile", PROFILE, "--set", new.0.as_str()]
        );
        let links = links();
        assert_eq!(links.program, READLINK);
        assert_eq!(links.arguments, ["-f", CURRENT, PROFILE]);
    }
}
