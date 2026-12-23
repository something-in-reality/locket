//! `nixos`: switches a NixOS host to the system that the declaration configures, reverts a switch
//! after which no other host answers, and places the host's files and apps.
//!
//! It is a [`Controller`] with one place, its own host. Beside the things that it shares with
//! `nix-darwin` ([`system::host`]) it has `boot`, the confirmation of the host's boot, and plans
//! how the host switches from what the host runs (`switch`).
//!
//! Beside the controller, it keeps the host's tokens fresh ([`refreshing`]) and publishes the
//! failures of the host's units (`failures`).
//!
//! Its setting `confirm-timeout` is how long a switch waits for another host's answer.

mod command;
mod failures;
mod layout;
mod switch;

use std::collections::BTreeMap;
use std::future::pending;
use std::pin::pin;
use std::time::Duration;

use bindings::exports::locket::controller::look;
use bindings::exports::wasi::cli::run;
use controller::{Change, Controller, Permit, Things};
use futures::future::{Either, select};
use locket::schema::database::Position;
use locket::schema::nix::{NIXOS, STORE, SYSTEM, StorePath, Systems};
use locket::schema::setting::HOST;
use locket::schema::{Name, Report, Transient as _};
use locket::{Declared, Process, setting, sleep};
use system::buckets::{Buckets, refreshing};
use system::host::{self, State, Step, Unit, Wanted};
use system::{Error, Need, Result};

use crate::command::Checks;
use crate::layout::Layout;
use crate::switch::{
    ACTIVATION, Act, Boot, CONFIRM_TIMEOUT, CONFIRMED, ConfirmTimeout, Host, KEPT, REVERT, RUN,
    STATE, SWITCH, TIMER, TRIED, Undo,
};

/// The thing that is the confirmation of the host's boot.
const BOOT: &str = "boot";

/// The wait between two looks at a unit that is changing the host.
const POLL: Duration = Duration::from_secs(5);

/// The component: it exports `wasi:cli/run`.
struct Component;

impl run::Guest for Component {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = running().await;
        eprintln!("nixos stopped: {}", Report::new(&error));
        Err(())
    }
}

impl look::Guest for Component {
    async fn look(declaration: Vec<u8>) -> locket::schema::Result<Vec<Vec<u8>>> {
        controller::look(Nixos::here(&Buckets::default())?, declaration).await
    }
}

/// Runs the controller, with what runs beside it.
async fn running() -> locket::Result<std::convert::Infallible> {
    let buckets = Buckets::default();
    let nixos = Nixos::here(&buckets)?;
    let making = pin!(controller::run(nixos));
    let (tokens, failures) = (pin!(refreshing(&buckets)), pin!(failures::publishing()));
    match select(making, select(tokens, failures)).await {
        Either::Left((stopped, _)) => stopped,
        Either::Right((Either::Left((never, _)) | Either::Right((never, _)), _)) => match never {},
    }
}

/// The controller of a NixOS host.
struct Nixos<'a> {
    /// The host.
    host: Name,
    /// How long a switch waits for another host's answer before it reverts.
    period: ConfirmTimeout,
    /// The host's buckets.
    buckets: &'a Buckets,
}

impl<'a> Nixos<'a> {
    /// Returns the controller of the host that the component runs on, whose buckets are `buckets`.
    ///
    /// # Errors
    ///
    /// Returns the error of a setting that is not there.
    fn here(buckets: &'a Buckets) -> locket::Result<Nixos<'a>> {
        Ok(Nixos {
            host: setting(HOST)?,
            period: setting(CONFIRM_TIMEOUT)?,
            buckets,
        })
    }
}

/// What is found of a thing of a NixOS host's own.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(untagged)]
enum Own {
    /// The system.
    System(Host),
    /// The boot.
    Boot(Boot),
}

impl Controller for Nixos<'_> {
    const NAME: Name = NIXOS;

    // The database may run on this host, or be what a switch repairs.
    const WAITS: bool = false;
    const OUTSIDE: bool = false;

    type Wanted = Wanted;
    type State = State<Own>;
    type Step = Step<Act>;

    async fn wanted(
        &self,
        declared: &Declared,
    ) -> locket::schema::Result<BTreeMap<String, Wanted>> {
        let wanted = Wanted::of(declared, &NIXOS, &self.host, self.buckets).await?;
        Ok([(self.host.to_string(), wanted)].into())
    }

    async fn find(&self, _: &str, wanted: &Wanted) -> locket::schema::Result<Things<State<Own>>> {
        let host = settled().await?;
        let boot = boot(&host.systems).await?;
        let own = [(SYSTEM, Own::System(host)), (BOOT, Own::Boot(boot))];
        Ok(host::find(&NIXOS, wanted, own).await?)
    }

    async fn changed(&self) -> Position {
        self.buckets.changed().await
    }

    /// Returns the files, the confirmation of the boot, the apps, and then the switch, so that a
    /// system starts with what it needs. What continues a trial comes before the apps, as its timer
    /// runs. A system whose boot awaits another host's answer awaits it too, so it is not settled before,
    /// and no other is tried.
    fn plan(wanted: &Wanted, found: &Things<State<Own>>) -> Vec<Change<Step<Act>>> {
        let own = |name: &str| match &found.get(name)?.state {
            State::Own(own) => Some(own),
            _ => None,
        };
        let mut changes = host::files(wanted, found);
        let apps = host::apps(wanted, found);
        let confirm = match own(BOOT) {
            Some(Own::Boot(Boot::Tried)) => vec![Act::Reach, Act::Confirm],
            Some(Own::Boot(Boot::Kept)) => vec![Act::Confirm],
            _ => Vec::new(),
        };
        if !confirm.is_empty() {
            let steps = confirm.iter().cloned().map(Step::Own).collect();
            changes.push(Change::to(BOOT, &Boot::Confirmed, steps));
        }
        let (Some(need), Some(Own::System(found))) = (&wanted.system, own(SYSTEM)) else {
            changes.extend(apps);
            return changes;
        };
        let acts = switch::steps(need, found);
        let begins = acts.iter().any(|act| matches!(act, Act::Try(_)));
        let fetch = begins.then(|| Step::Fetch(need.clone()));
        let awaits = confirm.contains(&Act::Reach) || !acts.is_empty();
        let confirm = awaits.then_some(confirm).into_iter().flatten();
        let acts = confirm.chain(acts).map(Step::Own);
        let steps: Vec<_> = fetch.into_iter().chain(acts).collect();
        let to = Systems::of(&need.system.path);
        let switch = (!steps.is_empty()).then(|| Change::to(SYSTEM, &to, steps));
        if begins {
            changes.extend(apps);
            let switch = switch.map(|switch| host::unless_refused(switch, need, &found.systems));
            changes.extend(switch);
        } else {
            changes.extend(switch);
            changes.extend(apps);
        }
        changes
    }

    async fn make(&self, _: &str, step: &Step<Act>, _: &Permit) -> locket::schema::Result<()> {
        let Some(act) = host::make(&NIXOS, step).await? else {
            return Ok(());
        };
        Ok(self.act(act).await?)
    }
}

impl Nixos<'_> {
    /// Performs `act`. A trial that fails for good is undone, and given up.
    ///
    /// # Errors
    ///
    /// Returns the errors of the programs and files, and [`Error::GivenUp`] for a trial given up.
    async fn act(&self, act: &Act) -> Result<()> {
        match act {
            Act::Reach => {
                let answered = pin!(locket::answered());
                match select(answered, pin!(sleep(self.period.0))).await {
                    Either::Left((answered, _)) => Ok(answered?),
                    Either::Right(_) => Err(transient("no other host of the locket answers")),
                }
            }
            Act::Confirm => Ok(locket::filesystem::write(RUN, CONFIRMED, &[]).await?),
            Act::Stop => {
                // A timer that has elapsed is not loaded, and the host is reverting.
                let stopped = Process::output(command::stop()).await;
                stopped.map_err(transient)?;
                Ok(())
            }
            Act::Reset(units) => ran(command::reset(units)).await,
            Act::Restore(runs) => install(runs, Checks::Skip).await,
            Act::Try(need) if reboots(&need.system.path).await? => {
                begin(need).await?;
                reboot(&need.system.path).await
            }
            Act::Try(need) => {
                ran(command::trial(self.period)).await?;
                begin(need).await?;
                activate(&need.system.path, self.period).await
            }
            Act::Activate(target) => activate(target, self.period).await,
            Act::Reboot(target) => reboot(target).await,
            Act::Commit(target) => {
                let previous = host::systems().await?.boots;
                let committed = install(target, Checks::Run).await;
                undone(committed, Undo::Activate(previous)).await?;
                keep(target).await
            }
            Act::End => keep(&host::systems().await?.runs).await,
            Act::GiveUp(why, undo) => give_up(why, undo).await,
        }
    }
}

/// Returns `why` as an error that may pass.
fn transient(why: impl std::fmt::Display) -> Error {
    locket::schema::Error::Retry(why.to_string()).into()
}

/// Runs `command` until it exits.
async fn ran(command: locket::Command) -> Result<()> {
    Process::output(command).await?;
    Ok(())
}

/// Sets the profile to `system`, and installs its boot entry with `checks`.
async fn install(system: &StorePath, checks: Checks) -> Result<()> {
    ran(host::set_profile(system)).await?;
    ran(command::boot(system, checks)).await
}

/// Begins the trial of the system that `need` names, in this boot.
async fn begin(need: &Need) -> Result<()> {
    locket::filesystem::write(RUN, TRIED, &[]).await?;
    host::begin(need).await
}

/// Records that the host has committed to `system`, which it runs, and ends the trial.
async fn keep(system: &StorePath) -> Result<()> {
    locket::filesystem::write(STATE, KEPT, system.as_str().as_bytes()).await?;
    host::end().await
}

/// Activates `target` under the rollback, whose timer is set to `period`, and waits until the
/// activation has ended.
async fn activate(target: &StorePath, period: ConfirmTimeout) -> Result<()> {
    let activated = async {
        ran(command::switch(target, period)).await?;
        let Host {
            systems,
            activation,
            ..
        } = settled().await?;
        match activation {
            Some(why) => Err(Error::Activation(why)),
            None if systems.runs != *target => Err(Error::Runs(systems.runs)),
            None => Ok(()),
        }
    };
    undone(activated.await, Undo::Revert).await
}

/// Reboots into `target`, and waits for the reboot to end the component.
async fn reboot(target: &StorePath) -> Result<()> {
    let runs = host::systems().await?.runs;
    let rebooting = async {
        install(target, Checks::Run).await?;
        ran(command::reboot()).await
    };
    undone(rebooting.await, Undo::Install(runs)).await?;
    pending().await
}

/// Returns `made`, the result of a step of a trial. If the step failed for good, gives the trial up
/// with `undo`.
async fn undone(made: Result<()>, undo: Undo) -> Result<()> {
    match made {
        Err(error) if !error.is_transient() => {
            give_up(&Report::new(&error).to_string(), &undo).await
        }
        made => made,
    }
}

/// Undoes the trial with `undo`, and ends it.
///
/// # Errors
///
/// Returns [`Error::GivenUp`] with `why`, and why the trial could not be undone if it could not. A
/// failure that may pass leaves the trial, to be given up again.
async fn give_up(why: &str, undo: &Undo) -> Result<()> {
    let undone = async {
        match undo {
            Undo::Nothing => return Ok(()),
            Undo::Install(system) => return install(system, Checks::Skip).await,
            Undo::Revert => {
                // Either fails if the timer elapses first. Whether the host reverted is found below.
                for command in command::revert() {
                    if let Err(error) = ran(command).await {
                        eprintln!("reverting: {}", Report::new(&error));
                    }
                }
            }
            Undo::Activate(system) => {
                install(system, Checks::Skip).await?;
                ran(command::restore()).await?;
            }
        }
        let found = settled().await?;
        match found.revert {
            Some(why) => Err(Error::Activation(why)),
            None if found.systems.runs != found.systems.boots => {
                Err(Error::Runs(found.systems.runs))
            }
            None => Ok(()),
        }
    };
    let why = match undone.await {
        Ok(()) => why.to_owned(),
        Err(error) if error.is_transient() => return Err(error),
        Err(error) => format!("{why}; revert failed: {}", Report::new(&error)),
    };
    Err(host::give_up(why).await)
}

/// Returns what is found of the host's systems, once no unit is changing them.
async fn settled() -> Result<Host> {
    let (timer, revert, activation) = loop {
        let shown = Process::output(command::show()).await?;
        let mut units = switch::units(&String::from_utf8_lossy(&shown));
        let mut unit = |name: &str| units.remove(name).unwrap_or_default();
        let (timer, revert, activation) = (unit(TIMER), unit(REVERT), unit(ACTIVATION));
        if ![&revert, &activation].contains(&&Unit::Active) {
            break (timer, revert, activation);
        }
        sleep(POLL).await;
    };
    let systems = host::systems().await?;
    let tried = locket::filesystem::read(RUN, TRIED).await?.is_some();
    Ok(Host {
        rebooted: systems.tries.is_some() && !tried,
        systems,
        reverts: timer == Unit::Active,
        activation: activation.failure(&command::log(SWITCH)).await?,
        // The timer's service writes no file.
        revert: match revert {
            Unit::Failed(why) => Some(why),
            Unit::Inactive | Unit::Active => None,
        },
    })
}

/// Returns what is found of the host's boot, which runs one of `systems`.
async fn boot(systems: &Systems) -> Result<Boot> {
    let assessment = Process::output(command::assessment()).await?;
    let counted = switch::counted(&String::from_utf8_lossy(&assessment))?;
    if !counted || locket::filesystem::read(RUN, CONFIRMED).await?.is_some() {
        return Ok(Boot::Confirmed);
    }
    let kept = locket::filesystem::read(STATE, KEPT).await?;
    let kept = kept.is_some_and(|kept| kept == systems.runs.as_str().as_bytes());
    // A system that was kept once, and is tried again, is judged again.
    let tried = systems.tries.as_ref() == Some(&systems.runs);
    Ok(if kept && !tried {
        Boot::Kept
    } else {
        Boot::Tried
    })
}

/// Returns whether switching from the running system to `target` requires a reboot, according
/// to their layouts. A layout file missing from the store contributes nothing to the layout.
async fn reboots(target: &StorePath) -> Result<bool> {
    let files = Process::output(command::layouts(target)).await?;
    let files = String::from_utf8_lossy(&files);
    let mut read = Vec::new();
    for path in files.lines() {
        let relative = path
            .strip_prefix(STORE)
            .and_then(|path| path.strip_prefix('/'));
        let relative = relative.ok_or_else(|| Error::Invalid {
            what: "store path",
            value: path.to_owned(),
        })?;
        read.push(locket::filesystem::read(STORE, relative).await?);
    }
    match read.as_slice() {
        [bootspec, fstab, to_bootspec, to_fstab] => {
            let running = Layout::read(bootspec.as_deref(), fstab.as_deref())?;
            let to = Layout::read(to_bootspec.as_deref(), to_fstab.as_deref())?;
            Ok(running.reboots(&to))
        }
        _ => Err(Error::Invalid {
            what: "layouts",
            value: files.into_owned(),
        }),
    }
}

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Component;

    wit_bindgen::generate!({
        path: ["../../core/locket/wit", "world.wit"],
        world: "locket:nixos-component/nixos",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:builder/store@3.0.0": ::system::builder::store,
            "locket:database/types@3.0.0": ::locket::database::types,
            "locket:database/read@3.0.0": ::locket::database::read,
            "locket:database/write@3.0.0": ::locket::database::write,
            "locket:kernel/host@3.0.0": ::locket::host,
            "locket:key/open@3.0.0": ::locket::key::open,
            "locket:key/token@3.0.0": ::locket::key::token,
            "locket:programs/unsafe@3.0.0": ::locket::programs,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
