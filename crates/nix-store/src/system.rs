//! What `nixos` and `nix-darwin` share in switching a host to the declaration: the round that
//! switches it ([`switch`]) over a [`Platform`], what a switch is toward and the stage it has
//! reached, the commands that set the system profile and read what the host runs, the host's
//! apps rooted, and the host's switches on `locket:switch@3`.
//!
//! A switch is of a declaration's serial. A switch of an older serial that has fetched and not
//! ended is finished first, as it changes the host; otherwise what is due of the declaration's
//! serial is [`due`]'s: a switch of this serial that ended stands, held or rejected, until a
//! declaration of a newer serial. A switch begins `Fetching`: the host fetches what the
//! declaration places on it ([`Declaration::holds`]) and roots its apps, then switches
//! to its system where the declaration states one it does not run; where it states none, the
//! switch ends once the host has fetched.
//!
//! A round observes the host, takes the step a pure function of what it observed returns, and
//! observes again, until there is none. What it observes toward a system, the steps of that
//! platform's own, and how they are taken, are the [`Platform`]'s.

use std::str::FromStr;
use std::time::Duration;

use locket::proc::proc::Command;
use locket::schema::declaration::Declaration;
use locket::schema::nix::{Due, Stage, StorePath, Switch, SwitchError, due};
use locket::schema::{Name, Transient as _};
use locket::{Followed, Process, Topic, setting, sleep};

use crate::store;
use crate::{Error, Result};

/// The wait before a round observes again a host a unit or a job is changing.
const POLL: Duration = Duration::from_secs(5);

/// What a round does next toward its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step<A> {
    /// Nothing, until the next declaration.
    Wait,
    /// Nothing yet: the host is changing, and the round observes it again after a pause.
    Poll,
    /// Publishes the switch at this stage.
    Publish(Stage),
    /// Fetches what the host holds: its system and each app placed on it.
    Fetch,
    /// Takes the platform's own step.
    Act(A),
}

/// What a step a round took leaves it to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acted {
    /// Observes the host again.
    Observe,
    /// Publishes the switch's end.
    Done(Result<(), SwitchError>),
    /// Ends the round: the host reboots into the system.
    Rebooting,
}

/// A platform a round switches a host of: what it observes of the host toward a system, what the
/// host does next as a pure function of that, and the steps of its own, taken.
pub trait Platform {
    /// What a round observes of the host toward a system.
    type Observed;
    /// A step of the platform's own.
    type Act;

    /// Observes the host toward `system`, the switch of `serial`, where `links` are the host's
    /// links and `fetched` is whether the round fetched what the host holds.
    ///
    /// # Errors
    ///
    /// Returns the error of a program or a file that reads the host.
    fn observe(
        &mut self,
        serial: u64,
        system: &StorePath,
        links: Links,
        fetched: bool,
    ) -> impl Future<Output = Result<Self::Observed>>;

    /// Returns what the host does next toward `system`, given the stage of its switch to it,
    /// `None` where none has begun, and what is observed of the host.
    fn next(
        system: &StorePath,
        stage: Option<&Stage>,
        observed: &Self::Observed,
    ) -> Step<Self::Act>;

    /// Takes `act` of the switch of `serial`, and returns what it leaves the round to do; a step
    /// that fails for good ends the switch, as [`taken`] states.
    ///
    /// # Errors
    ///
    /// Returns a failure that ends the round and publishes nothing: one that may pass, and one
    /// the platform publishes no end for.
    fn act(&mut self, serial: u64, act: Self::Act) -> impl Future<Output = Result<Acted>>;
}

/// Returns what a round does next toward a target at `stage` of its switch, `None` where none
/// has begun, `fetched` being whether the round fetched what the host holds: toward a `system`,
/// what the platform `P` returns of what is observed; toward none, the host fetches what it
/// holds, and then the switch ends.
fn next<P: Platform>(
    stage: Option<&Stage>,
    fetched: bool,
    system: Option<(&StorePath, &P::Observed)>,
) -> Step<P::Act> {
    match (system, stage) {
        (Some((system, observed)), stage) => P::next(system, stage, observed),
        (None, None) => Step::Publish(Stage::Fetching),
        (None, Some(Stage::Done(_))) => Step::Wait,
        (None, Some(_)) if !fetched => Step::Fetch,
        (None, Some(_)) => Step::Publish(Stage::Done(Ok(()))),
    }
}

/// Returns what a step that ended `ended` leaves its round to do: observe the host again where
/// it was taken, and end the switch with why where it failed for good.
///
/// # Errors
///
/// Returns the failure that may pass, which ends the round.
pub fn taken(ended: Result<()>) -> Result<Acted> {
    match ended {
        Ok(()) => Ok(Acted::Observe),
        Err(error) if error.is_transient() => Err(error),
        Err(error) => Ok(Acted::Done(Err(error.into()))),
    }
}

/// Switches the host toward what `declaration` states of it on `platform`, until the round has
/// no step to take.
///
/// Each time, it reads the host's links, what its switch is toward and the stage it has reached;
/// observes the host through `platform` where the target states a system; and takes the step a
/// pure function of what it read and observed returns. Each switch it publishes is conditional
/// on the host's newest it folded.
///
/// # Errors
///
/// Returns the errors of the setting [`HOST`](locket::schema::setting::HOST), of the log, of
/// reading the host, and of a step that ends the round.
pub async fn switch<P: Platform>(mut platform: P, declaration: &Declaration) -> Result<()> {
    let host: Name = setting(locket::schema::setting::HOST)?;
    let mut switches = Switches::read(&host).await?;
    let mut fetched = None;
    loop {
        let links = Links::read().await?;
        let Some(target) = target(declaration, &host, switches.last(), &links) else {
            return Ok(());
        };
        let reached = stage(&target, switches.last(), &links).cloned();
        let has_fetched = fetched == Some(target.serial);
        let observed = match &target.system {
            Some(system) => {
                let observed = platform.observe(target.serial, system, links, has_fetched);
                Some((system, observed.await?))
            }
            None => None,
        };
        let toward = observed
            .as_ref()
            .map(|(system, observed)| (*system, observed));
        let acted = match next::<P>(reached.as_ref(), has_fetched, toward) {
            Step::Wait => return Ok(()),
            Step::Poll => {
                sleep(POLL).await;
                continue;
            }
            Step::Publish(stage) => {
                switches.publish(&target, stage).await?;
                continue;
            }
            Step::Fetch => taken(fetch(declaration, &host).await.map(|()| {
                fetched = Some(target.serial);
            }))?,
            Step::Act(act) => platform.act(target.serial, act).await?,
        };
        match acted {
            Acted::Observe => {}
            Acted::Done(outcome) => {
                switches.publish(&target, Stage::Done(outcome)).await?;
            }
            Acted::Rebooting => return Ok(()),
        }
    }
}

/// The system profile: the system the host boots.
pub const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the host runs, which activation writes.
pub const CURRENT: &str = "/run/current-system";

/// The program that resolves links.
pub const READLINK: &str = "readlink";

/// The program that sets a profile.
const NIX_ENV: &str = "nix-env";

/// The prefix of the links of [`store::ROOTS`] that root a host's apps.
const APPS: &str = "app";

/// What a host's switch is toward: a declaration's serial, and the system it states.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    /// The serial.
    serial: u64,
    /// The system; `None` where the declaration states none, and the host runs its image.
    system: Option<StorePath>,
}

/// Returns what `host` switches toward, given `declaration`, the host's newest switch `last`,
/// and `links`, the systems the host runs and boots: an older switch past its fetch that has not
/// ended; else the declaration, where a switch of its serial is due, or where one ended `Ok` and
/// the host neither runs nor boots its system, as a machine made again runs its image. `None`
/// where none is.
fn target(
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
fn stage<'a>(target: &Target, last: Option<&'a Switch>, links: &Links) -> Option<&'a Stage> {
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
async fn fetch(declaration: &Declaration, host: &str) -> Result<()> {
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

/// Returns the command that sets the system profile to `system`, which the store holds.
pub fn set_profile(system: &StorePath) -> Command {
    Command::new(
        NIX_ENV,
        ["--profile", PROFILE, "--set", &system.0].map(str::to_owned),
    )
}

/// Returns the command that prints the system the host runs and the one its profile names, each
/// link resolved whole, one per line.
fn links() -> Command {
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
    async fn read() -> Result<Links> {
        String::from_utf8_lossy(&Process::start(links()).await?.output().await?).parse()
    }
}

/// The host's switches on `locket:switch@3`, folded as they change: its newest, which the next
/// switch published is conditional on.
#[derive(Debug)]
struct Switches {
    host: Name,
    followed: Followed<Switch>,
}

impl Switches {
    /// Subscribes to the switches of `host`, and folds them as they stand.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] where the log cannot answer, or the component is not granted to
    /// read `locket:switch@3`.
    async fn read(host: &Name) -> Result<Switches> {
        Ok(Switches {
            host: host.clone(),
            followed: Topic::<Switch>::new().follow_key(host).await?,
        })
    }

    /// Returns the host's newest switch; `None` where it has none.
    fn last(&self) -> Option<&Switch> {
        let newest = self.followed.table().get(self.host.as_str());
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
    async fn publish(&mut self, target: &Target, stage: Stage) -> Result<bool> {
        let switch = Switch {
            host: self.host.clone(),
            serial: target.serial,
            system: target.system.clone(),
            stage,
        };
        let when = self.followed.table().when(self.host.as_str());
        let appended = Topic::<Switch>::new().set_when(&switch, when).await?;
        match appended {
            Ok(offset) => self.followed.reach(offset).await?,
            Err(_) => *self = Switches::read(&self.host).await?,
        }
        Ok(appended.is_ok())
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::nix::Exited;
    use locket::schema::test::{GUEST, declaration, path};

    use super::*;

    /// A platform whose one step is its own.
    struct Own;

    impl Platform for Own {
        type Observed = ();
        type Act = ();

        async fn observe(&mut self, _: u64, _: &StorePath, _: Links, _: bool) -> Result<()> {
            Ok(())
        }

        fn next(_: &StorePath, _: Option<&Stage>, (): &()) -> Step<()> {
            Step::Act(())
        }

        async fn act(&mut self, _: u64, (): ()) -> Result<Acted> {
            Ok(Acted::Observe)
        }
    }

    #[test]
    fn a_switch_to_no_system_fetches_and_then_ends() {
        let next = |stage: Option<Stage>, fetched| next::<Own>(stage.as_ref(), fetched, None);
        assert_eq!(next(None, false), Step::Publish(Stage::Fetching));
        assert_eq!(next(Some(Stage::Fetching), false), Step::Fetch);
        assert_eq!(
            next(Some(Stage::Fetching), true),
            Step::Publish(Stage::Done(Ok(())))
        );
        assert_eq!(next(Some(Stage::Done(Ok(()))), true), Step::Wait);
    }

    #[test]
    fn a_switch_to_a_system_takes_the_platforms_step() {
        let system = path("system");
        let step = next::<Own>(None, false, Some((&system, &())));
        assert_eq!(step, Step::Act(()));
    }

    #[test]
    fn a_step_that_fails_for_good_ends_the_switch_and_one_that_may_pass_the_round() {
        let exited = Exited {
            program: "nix".to_owned(),
            status: 1,
            output: String::new(),
        };
        let failed = taken(Err(Error::Exited(exited.clone())));
        let ended = Acted::Done(Err(SwitchError::Exited(exited)));
        assert_eq!(failed.ok(), Some(ended));
        let transient = Error::Locket(locket::schema::Error::Retry("unreached".to_owned()));
        assert!(taken(Err(transient)).is_err());
        assert_eq!(taken(Ok(())).ok(), Some(Acted::Observe));
    }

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
