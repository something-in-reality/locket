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
use locket::schema::log::{Start, Table};
use locket::schema::nix::{Due, Stage, StorePath, Switch, due};
use locket::{Process, Subscription, Topic};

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
    switches: &mut Switches,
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
    Command::new(
        NIX_ENV,
        ["--profile", PROFILE, "--set", &system.0].map(str::to_owned),
    )
}

/// Returns the command that prints the system the host runs and the one its profile names, each
/// link resolved whole, one per line.
pub fn links() -> Command {
    Command::new(READLINK, ["-f", CURRENT, PROFILE].map(str::to_owned))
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
        String::from_utf8_lossy(&Process::start(links()).await?.output().await?).parse()
    }
}

/// The host's switches on `locket:switch@3`, folded as they change: its newest, which the next
/// switch published is conditional on.
#[derive(Debug)]
pub struct Switches {
    host: Name,
    subscription: Subscription<Switch>,
    table: Table<Switch>,
}

impl Switches {
    /// Subscribes to the switches of `host`, and folds them as they stand.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] where the log cannot answer, or the component is not granted to
    /// read `locket:switch@3`.
    pub async fn read(host: &Name) -> Result<Switches> {
        let topic = Topic::<Switch>::new();
        let mut subscription = topic.subscribe_key(host, Start::Newest).await?;
        let mut table = Table::default();
        subscription.changed(&mut table).await?;
        Ok(Switches {
            host: host.clone(),
            subscription,
            table,
        })
    }

    /// Returns the host's newest switch; `None` where it has none.
    pub fn last(&self) -> Option<&Switch> {
        let newest = self.table.get(self.host.as_str());
        newest.and_then(|event| event.value.as_ref())
    }

    /// Publishes the switch toward `target` at `stage`, where the host's newest switch is
    /// [`last`](Switches::last), and returns whether it was. `last` is then the switch published,
    /// or, after a conflict, the host's newest as it is read again.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] where the log cannot take it: a `log` host is unreachable, or
    /// the component is not granted to write `locket:switch@3`.
    pub async fn publish(&mut self, target: &Target, stage: Stage) -> Result<bool> {
        let switch = Switch {
            host: self.host.clone(),
            serial: target.serial,
            system: target.system.clone(),
            stage,
        };
        let when = self.table.when(self.host.as_str());
        let appended = Topic::<Switch>::new().set_when(&switch, when).await?;
        match appended {
            Ok(offset) => self.subscription.reach(&mut self.table, offset).await?,
            Err(_) => *self = Switches::read(&self.host).await?,
        }
        Ok(appended.is_ok())
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::test::{GUEST, declaration, path};

    use super::*;

    #[test]
    fn an_older_switch_past_its_fetch_is_finished_first() {
        let declaration = Declaration {
            serial: 2,
            ..declaration()
        };
        let older = Switch {
            host: GUEST,
            serial: 1,
            system: Some(path("system-older")),
            stage: Stage::Switching,
        };
        let links = Links {
            current: path("system-older"),
            profile: path("system-old"),
        };
        let finished = Target {
            serial: 1,
            system: Some(path("system-older")),
        };
        let target = target(&declaration, GUEST.as_str(), Some(&older), &links);
        assert_eq!(target, Some(finished));
    }

    #[test]
    fn a_switch_is_taken_again_where_the_host_runs_neither_system() {
        let declaration = declaration();
        let system = declaration.hosts[&GUEST]
            .system
            .clone()
            .map(|built| built.path);
        let ended = Switch {
            host: GUEST,
            serial: 1,
            system: system.clone(),
            stage: Stage::Done(Ok(())),
        };
        let links = Links {
            current: path("system-guest-0"),
            profile: path("system-guest-0"),
        };
        let again = Target { serial: 1, system };
        let target = target(&declaration, GUEST.as_str(), Some(&ended), &links);
        assert_eq!(target, Some(again));
    }
}
