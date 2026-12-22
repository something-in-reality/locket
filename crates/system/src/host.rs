//! Code shared by `nixos` and `nix-darwin` for switching a host to the declaration: the round
//! that performs the switch ([`switch`]) on a [`Platform`], the switch's target and the stage it
//! has reached, the commands that set the system profile and read the system the host runs, the
//! roots for the host's apps, and the host's switches on `locket.switch.v4`.
//!
//! Each switch belongs to a declaration's serial. A switch at an older serial that has fetched
//! and not ended is finished first, because it is changing the host. Otherwise, [`due`] decides
//! what is due for the declaration's serial: a switch at this serial that has ended, whether
//! applied or rejected, remains final until a declaration with a newer serial, unless it was
//! applied and the host neither runs nor boots its system. A switch begins
//! at `Fetching`: the host fetches the paths the declaration assigns to it ([`holds`]) and adds
//! roots for its apps, then switches to its system if the declaration configures one that the
//! host does not run. If the declaration configures no system, the switch ends once the host has
//! fetched. A declaration whose format this version does not read is switched to through its
//! envelope: the host fetches and switches to the system it names, and the next version, once
//! running, fetches the declaration's apps in a round whose switch has ended.
//!
//! A round observes the host, takes the step returned by a pure function of the observation, and
//! observes again, until there is no step. The [`Platform`] defines what is observed for a
//! system, the platform-specific steps, and how they are performed.

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use locket::Command;
use locket::Declared;
use locket::schema::nix::narinfo::CacheKey;
use locket::schema::nix::{Stage, StorePath, Switch};
use locket::schema::{Name, Report, Transient as _};
use locket::{Followed, Process, Topic, setting, sleep};

use crate::store;
use crate::{Due, Error, Result, due, holds};

/// The delay before a round observes a host again while a unit or a job is changing it.
const POLL: Duration = Duration::from_secs(5);

/// The next action of a round toward its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step<A> {
    /// Does nothing until the next declaration.
    Wait,
    /// Does nothing yet: the host is changing, and the round observes it again after a pause.
    Poll,
    /// Publishes the switch at this stage.
    Publish(Stage),
    /// Fetches the paths assigned to the host: its system and each app placed on it.
    Fetch,
    /// Performs a platform-specific step.
    Act(A),
}

/// What a round does after a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acted {
    /// Observes the host again.
    Observe,
    /// Publishes the switch at this stage: its end, or the stage a platform's step reached.
    Publish(Stage),
    /// Ends the round, because the host is rebooting into the system.
    Rebooting,
}

/// A platform whose hosts a round switches. It defines what is observed of a host for a system,
/// the host's next step as a pure function of that observation, and how its own steps are
/// performed.
pub trait Platform {
    /// The state a round observes of the host for a system.
    type Observed;
    /// A platform-specific step.
    type Act;

    /// Observes the host for `system`, the target of the switch at `serial`. `links` are the
    /// host's links, and `fetched` is whether the round has fetched the host's paths.
    ///
    /// # Errors
    ///
    /// Returns the error of a program or file that reads the host's state.
    fn observe(
        &mut self,
        serial: u64,
        system: &StorePath,
        links: Links,
        fetched: bool,
    ) -> impl Future<Output = Result<Self::Observed>>;

    /// Returns the host's next step toward `system`, given the stage of the switch to it (`None`
    /// if no switch has begun) and the observed state of the host.
    fn next(
        system: &StorePath,
        stage: Option<&Stage>,
        observed: &Self::Observed,
    ) -> Step<Self::Act>;

    /// Performs `act` for the switch at `serial`, and returns what the round does next. A step
    /// that fails permanently ends the switch, as described in [`taken`].
    ///
    /// # Errors
    ///
    /// Returns a failure that ends the round without publishing anything: a transient failure,
    /// or one for which the platform publishes no end.
    fn act(&mut self, serial: u64, act: Self::Act) -> impl Future<Output = Result<Acted>>;
}

/// Returns the next step of a round toward a target whose switch is at `stage` (`None` if no
/// switch has begun), where `fetched` is whether the round has fetched the host's paths. For a
/// target with a `system`, returns the step platform `P` computes from the observed state. For
/// a target with no system, the host fetches its paths, and then the switch ends.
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

/// Returns what a round does after a step whose result is `ended`: observe the host again if the
/// step succeeded, or end the switch with the cause if it failed permanently.
///
/// # Errors
///
/// Returns a transient failure, which ends the round.
pub fn taken<T, E: Into<Error>>(ended: Result<T, E>) -> Result<Acted> {
    match ended.map_err(Into::into) {
        Ok(_) => Ok(Acted::Observe),
        Err(error) if error.is_transient() => Err(error),
        Err(error) => Ok(Acted::Publish(Stage::Done(Err(error.into())))),
    }
}

/// Runs the component `name`, which switches its host, for as long as it runs: each round places
/// the host's sealed files ([`secrets::placed`](crate::secrets::placed)), then switches the host
/// on the platform `platform` returns toward the newest declaration ([`switch`]), as
/// [`reconcile`](crate::reconcile) calls it; beside the rounds, each bucket's token file is kept
/// current ([`secrets::refreshing`](crate::secrets::refreshing)).
///
/// Returns once the component stops, after writing why to standard error as `<name> stopped`.
pub async fn run<P: Platform>(name: &str, platform: impl Fn() -> Result<P>) {
    let platform = &platform;
    let round = move |declared: Arc<Declared>| async move {
        crate::secrets::placed().await;
        switch(platform()?, &declared).await
    };
    let switching = crate::reconcile("switching the host", round);
    let Err(error) = crate::secrets::refreshing(switching).await;
    eprintln!("{name} stopped: {}", Report::new(&error));
}

/// Switches the host on `platform` toward the configuration `declared` specifies for it, until
/// the round has no step to take.
///
/// Each iteration reads the host's links, the target of its switch and the stage reached;
/// observes the host through `platform` if the target has a system; and takes the step returned
/// by a pure function of what it read and observed. Each switch it publishes is conditional on
/// the host's newest switch in the fold. A switch that has ended is still observed, so the
/// platform confirms a counted boot of the system it switched to. A round that finds the switch
/// ended without fetching fetches what the host holds, which adds what a switch through an unread
/// envelope left out.
///
/// # Errors
///
/// Returns the errors of the setting [`HOST`](locket::schema::setting::HOST), of the database, of
/// reading the host, and of a step that ends the round.
pub async fn switch<P: Platform>(mut platform: P, declared: &Declared) -> Result<()> {
    let host: Name = setting(locket::schema::setting::HOST)?;
    let mut switches = Switches::read(&host).await?;
    let mut fetched = None;
    loop {
        let links = Links::read().await?;
        let (target, reached) = target(declared, &host, switches.last(), &links);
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
            Step::Wait => {
                if fetched.is_none() {
                    fetch(declared, &host).await?;
                }
                return Ok(());
            }
            Step::Poll => {
                sleep(POLL).await;
                continue;
            }
            Step::Publish(stage) => {
                switches.publish(&target, stage).await?;
                continue;
            }
            Step::Fetch => taken(fetch(declared, &host).await.map(|()| {
                fetched = Some(target.serial);
            }))?,
            Step::Act(act) => platform.act(target.serial, act).await?,
        };
        match acted {
            Acted::Observe => {}
            Acted::Publish(stage) => switches.publish(&target, stage).await?,
            Acted::Rebooting => return Ok(()),
        }
    }
}

/// The system profile, which names the system the host boots.
pub const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the host runs, written by activation.
pub const CURRENT: &str = "/run/current-system";

/// The program that resolves links.
pub const READLINK: &str = "readlink";

/// The program that sets a profile.
const NIX_ENV: &str = "nix-env";

/// The prefix of the links in [`store::ROOTS`] that are roots for a host's apps.
const APPS: &str = "app";

/// The target of a host's switch: a declaration's serial, and the system it configures.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    /// The serial.
    serial: u64,
    /// The system; `None` if the declaration configures none and the host runs its image.
    system: Option<StorePath>,
}

/// Returns the target of `host`'s switch, given `declared`, the host's newest switch `last`, and
/// `links`, the systems the host runs and boots, with the stage the switch to it has reached
/// (`None` if none has begun). The newest envelope names the serial and the system.
///
/// The target is an older switch that is past its fetch and has not ended. Otherwise it is the
/// declaration, where [`due`] returns that a switch at its serial is due, or the last switch's
/// ended stage where it returns that it is done. The outcome of a switch that ended `Ok` is
/// present while the host runs or boots its system, so a switch begins again where the host does
/// neither, as when a recreated machine runs its image.
fn target(
    declared: &Declared,
    host: &Name,
    last: Option<&Switch>,
    links: &Links,
) -> (Target, Option<Stage>) {
    let serial = declared.envelope.serial;
    if let Some(last) = last.filter(|last| last.serial < serial && changing(last)) {
        let target = Target {
            serial: last.serial,
            system: last.system.clone(),
        };
        return (target, Some(last.stage.clone()));
    }
    let system = declared.envelope.systems.get(host);
    let target = Target {
        serial,
        system: system.map(|system| system.path.clone()),
    };
    let runs = |system: &StorePath| links.current == *system || links.profile == *system;
    let present = last.is_none_or(|last| {
        last.serial != serial
            || !matches!(last.stage, Stage::Done(Ok(())))
            || target.system.as_ref().is_none_or(runs)
    });
    let stage = match due(serial, last.map(Switch::attempt), present) {
        Due::Done => last,
        Due::Begin => None,
        Due::Resume => last.filter(|last| last.serial == serial),
    };
    (target, stage.map(|last| last.stage.clone()))
}

/// Returns whether `switch` has changed the system the host runs or boots and has not ended.
fn changing(switch: &Switch) -> bool {
    matches!(
        switch.stage,
        Stage::Switching | Stage::Rebooting { .. } | Stage::Confirming
    )
}

/// Fetches the paths `declared` assigns to `host` ([`holds`]) with [`store::fetch`], trusting the
/// key of each builder of the declaration it reads. Where it reads the newest declaration, adds a
/// root under [`APPS`] for each of the host's apps, and removes the links of all other apps.
///
/// # Errors
///
/// As [`store::fetch`] and [`store::keep`].
async fn fetch(declared: &Declared, host: &Name) -> Result<()> {
    let declaration = &declared.declaration;
    let keys: Vec<CacheKey> = (declaration.builders.iter())
        .map(|builder| builder.key.clone())
        .collect();
    store::fetch(declared.envelope.serial, &holds(declared, host), &keys).await?;
    if declared.unread() {
        return Ok(());
    }
    let apps: Vec<StorePath> = declaration
        .components
        .values()
        .filter(|component| component.runs_on(host))
        .filter_map(|component| component.built())
        .map(|built| built.path.clone())
        .collect();
    store::keep(APPS, &apps).await
}

/// Returns the command that sets the system profile to `system`, which must be in the store.
pub fn set_profile(system: &StorePath) -> Command {
    Command::new(NIX_ENV, ["--profile", PROFILE, "--set", system.as_str()])
}

/// Returns the command that prints the system the host runs and the system its profile names,
/// one per line, with each link fully resolved.
fn links() -> Command {
    Command::new(READLINK, ["-f", CURRENT, PROFILE])
}

/// The state of a unit that a switch runs: a systemd unit on NixOS, or a launchd job on a Mac.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Unit {
    /// Not running, and its last run, if any, did not fail.
    #[default]
    Inactive,
    /// Running, starting or stopping, or a timer waiting to elapse.
    Active,
    /// Not running, and its last run failed. Contains the reason: the last lines it wrote, or the
    /// service manager's result.
    Failed(String),
}

impl Unit {
    /// Returns the unit, with the reason of a failure replaced by the last lines of its file `log`
    /// in [`LOGS`](crate::log::LOGS), where it wrote any.
    ///
    /// # Errors
    ///
    /// As [`log::last`](crate::log::last).
    pub async fn logged(self, log: &str) -> Result<Unit> {
        let Unit::Failed(result) = self else {
            return Ok(self);
        };
        let lines = crate::log::last(log).await?;
        Ok(Unit::Failed(if lines.is_empty() { result } else { lines }))
    }
}

/// The systems named by a host's links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Links {
    /// The system the host runs ([`CURRENT`]).
    pub current: StorePath,
    /// The system the profile names, which the host boots ([`PROFILE`]).
    pub profile: StorePath,
}

impl FromStr for Links {
    type Err = Error;

    /// Parses the output of `links`.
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
    /// Returns the error of running [`links`], and [`Error::Invalid`] if its output is not
    /// exactly two store paths.
    async fn read() -> Result<Links> {
        String::from_utf8_lossy(&Process::output(links()).await?).parse()
    }
}

/// The host's switches on `locket.switch.v4`, folded as they change. The fold keeps the host's
/// newest switch, on which the next published switch is conditional.
#[derive(Debug)]
struct Switches {
    host: Name,
    followed: Followed<Switch>,
}

impl Switches {
    /// Subscribes to the switches of `host`, and folds their current state.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] if the database cannot respond, or the component is not connected
    /// to read `locket.switch.v4`.
    async fn read(host: &Name) -> Result<Switches> {
        Ok(Switches {
            host: host.clone(),
            followed: Topic::<Switch>::new().follow_key(host).await?,
        })
    }

    /// Returns the host's newest switch, or `None` if it has none.
    fn last(&self) -> Option<&Switch> {
        let newest = self.followed.table().get(self.host.as_str());
        newest.and_then(|event| event.value.as_ref())
    }

    /// Publishes the switch toward `target` at `stage`, conditional on the host's newest switch
    /// being [`last`](Switches::last). Afterwards, `last` is the published switch or, after a
    /// conflict, the host's newest switch as read again.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] if the database cannot accept it because no member answers,
    /// or the component is not connected to write `locket.switch.v4`.
    async fn publish(&mut self, target: &Target, stage: Stage) -> Result<()> {
        let switch = Switch {
            host: self.host.clone(),
            serial: target.serial,
            system: target.system.clone(),
            stage,
        };
        let expected = self.followed.table().expected(self.host.as_str());
        let appended = Topic::<Switch>::new().update(&switch, expected).await?;
        match appended {
            Ok(offset) => self.followed.reach(offset).await?,
            Err(_) => *self = Switches::read(&self.host).await?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use locket::schema::declaration::{Declaration, Envelope};
    use locket::schema::kernel::Exit;
    use locket::schema::nix::{Exited, SwitchError};
    use locket::schema::test::{GUEST, LOCKET, declaration, path, root};

    use super::*;

    /// Returns `declaration` as the host's kernel stores it, sealed by the canonical locket.
    fn declared(declaration: Declaration) -> Declared {
        Declared {
            envelope: Envelope::seal(&declaration, &root(0).child(&LOCKET)).envelope,
            declaration: Arc::new(declaration),
        }
    }

    /// A platform whose only step is its own platform-specific step.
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
            status: Exit::Exited(1),
            output: String::new(),
        };
        let failed = taken(Err::<(), _>(Error::Exited(exited.clone())));
        let ended = Acted::Publish(Stage::Done(Err(SwitchError::Exited(exited))));
        assert_eq!(failed.ok(), Some(ended));
        let transient = Error::from(locket::schema::Error::Retry("unreached".to_owned()));
        assert!(taken(Err::<(), _>(transient)).is_err());
        assert_eq!(taken(Ok::<(), Error>(())).ok(), Some(Acted::Observe));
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
        let target = target(&declared(declaration), &GUEST, Some(&older), &links);
        assert_eq!(target, (finished, Some(Stage::Switching)));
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
        let target = target(&declared(declaration), &GUEST, Some(&ended), &links);
        assert_eq!(target, (again, None));
    }

    #[test]
    fn a_switch_ended_while_the_host_runs_its_system_stays_the_target_at_its_end() {
        let declaration = declaration();
        let system = declaration.hosts[&GUEST]
            .system
            .clone()
            .map(|built| built.path);
        let done = Stage::Done(Ok(()));
        let ended = Switch {
            host: GUEST,
            serial: 1,
            system: system.clone(),
            stage: done.clone(),
        };
        let runs = system.clone().expect("a system");
        let links = Links {
            current: runs.clone(),
            profile: runs,
        };
        let at = Target { serial: 1, system };
        let target = target(&declared(declaration), &GUEST, Some(&ended), &links);
        assert_eq!(target, (at, Some(done)));
    }
}
