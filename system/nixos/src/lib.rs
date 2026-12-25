//! `nixos`: switches a NixOS host to its declared system, confirms its boot, and places its files.
//! Beside that it keeps the host's tokens fresh, and publishes the failures of its units.

mod boots;
mod command;
mod failures;
mod switch;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::pending;
use std::pin::pin;
use std::time::Duration;

use controller::{Change, Controller, Facts, Permit, Resources};
use futures::future::{Either, select};
use host::storage::refreshing;
use host::{CURRENT, Error, Need, Result};
use host::{State, Step, Unit, Wanted};
use locket::schema::nix::{Boots, NIXOS, STORE, SYSTEM, StorePath, Systems};
use locket::schema::setting::{HOST, VERSION};
use locket::schema::{Name, Report, Transient as _};
use locket::{Declared, Process, setting, sleep};

use crate::command::Checks;
use crate::switch::{
    ACTIVATION, Act, Boot, CONFIRM_TIMEOUT, CONFIRMED, ConfirmTimeout, Host, KEPT, REVERT, RUN,
    STATE, SWITCH, TIMER, TRIED, Undo,
};

const BOOT: &str = "boot";

const POLL: Duration = Duration::from_secs(5);

controller::export!(Nixos::here()?, beside(setting(HOST)?));

struct Nixos {
    host: Name,
    period: ConfirmTimeout,
}

impl Nixos {
    fn here() -> locket::Result<Nixos> {
        Ok(Nixos {
            host: setting(HOST)?,
            period: setting(CONFIRM_TIMEOUT)?,
        })
    }
}

/// Keeps the tokens of `host` fresh, and publishes the failures of its units.
async fn beside(host: Name) -> Infallible {
    let tokens = pin!(refreshing(&host));
    let failures = pin!(failures::publishing());
    select(tokens, failures).await.factor_first().0
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(untagged)]
enum Own {
    System {
        #[serde(flatten)]
        host: Box<Host>,
        /// What the system boots that the host runs.
        #[serde(skip)]
        boots: Box<Boots>,
    },
    Boot(Boot),
}

impl Controller for Nixos {
    const NAME: Name = NIXOS;

    type Wanted = Wanted;
    type State = State<Own>;
    type Step = Step<Act>;

    async fn wanted(
        &self,
        declared: &Declared,
        _: &Facts,
    ) -> locket::schema::Result<BTreeMap<String, Wanted>> {
        let wanted = Wanted::of(declared, &NIXOS, &self.host).await?;
        Ok([(self.host.to_string(), wanted)].into())
    }

    async fn find(
        &self,
        _: &str,
        wanted: &Wanted,
    ) -> locket::schema::Result<Resources<State<Own>>> {
        let host = Box::new(settled().await?);
        let boot = boot(&host.systems).await?;
        let boots = Box::new(boots(CURRENT).await?);
        let own = [
            (SYSTEM, Own::System { host, boots }),
            (BOOT, Own::Boot(boot)),
        ];
        Ok(host::find(wanted, own).await?)
    }

    /// Returns the files, the confirmation of the boot, and then the switch, so that a system starts
    /// with what it needs. While a boot awaits another host's answer its system does too, and no other
    /// is tried.
    fn plan(wanted: &Wanted, found: &Resources<State<Own>>) -> Vec<Change<State<Own>, Step<Act>>> {
        let own = |name: &str| match &found.get(name)?.state {
            State::Own(own) => Some(own),
            _ => None,
        };
        let mut changes = host::files(wanted, found);
        let confirm = match own(BOOT) {
            Some(Own::Boot(Boot::Tried)) => vec![Act::Reach, Act::Confirm],
            Some(Own::Boot(Boot::Kept)) => vec![Act::Confirm],
            _ => Vec::new(),
        };
        if !confirm.is_empty() {
            let steps = confirm.iter().cloned().map(Step::Own).collect();
            changes.push(Change::to(
                BOOT,
                State::Own(Own::Boot(Boot::Confirmed)),
                steps,
            ));
        }
        let (Some(need), Some(Own::System { host, boots })) = (&wanted.system, own(SYSTEM)) else {
            return changes;
        };
        let acts = switch::steps(need, host);
        let begins = acts.iter().any(|act| matches!(act, Act::Try(_)));
        let switches = begins || acts.iter().any(|act| matches!(act, Act::Reboot(_)));
        let to = wanted.boots.as_ref().filter(|_| switches);
        let restarts = to.and_then(|to| boots::restarts(boots, to));
        let fetch = begins.then(|| Step::Fetch(need.clone()));
        let awaits = confirm.contains(&Act::Reach) || !acts.is_empty();
        let confirm = awaits.then_some(confirm).into_iter().flatten();
        let acts = confirm.chain(acts).map(Step::Own);
        let steps: Vec<_> = fetch.into_iter().chain(acts).collect();
        let to = State::Own(Own::System {
            host: Box::new(Host::of(&need.system.path)),
            boots: boots.clone(),
        });
        let switch =
            (!steps.is_empty()).then(|| Change::to(SYSTEM, to, steps).restarting(restarts));
        changes.extend(switch.map(|switch| match begins {
            true => host::unless_refused(switch, need, &host.systems),
            false => switch,
        }));
        changes
    }

    async fn make(&self, _: &str, step: &Step<Act>, _: &Permit) -> locket::schema::Result<()> {
        let Some(act) = host::make(step).await? else {
            return Ok(());
        };
        Ok(self.act(act).await?)
    }
}

impl Nixos {
    /// Performs `act`. A trial that fails for good is undone, and given up.
    async fn act(&self, act: &Act) -> Result<()> {
        match act {
            Act::Reach => {
                let answered = pin!(locket::answered());
                match select(answered, pin!(sleep(self.period.0))).await {
                    Either::Left((answered, _)) => Ok(answered?),
                    Either::Right(_) => Err(transient("no other host of the locket answers")),
                }
            }
            Act::Await => {
                while settled().await?.replaced {
                    sleep(POLL).await;
                }
                Ok(())
            }
            Act::Confirm => Ok(locket::filesystem::write(RUN, CONFIRMED, &[]).await?),
            Act::Stop => {
                // A timer that has elapsed is not loaded, and the host is reverting.
                let stopped = Process::output(command::stop()).await;
                stopped.map_err(transient)?;
                Ok(())
            }
            Act::Reset(units) => ran(command::reset(units)).await,
            // Nothing is tried yet, and what a newer declaration interrupted may still write the entry.
            Act::Restore(runs) => {
                let restored = install(runs, Checks::Skip).await;
                restored.map_err(|error| transient(Report::new(&error)))
            }
            Act::Try(need) if restarts(&need.system.path).await? => {
                begin(need).await?;
                reboot(&need.system.path).await
            }
            Act::Try(need) => {
                // The time of the trial begins once the host can activate it.
                ran(command::wait()).await?;
                ran(command::trial(self.period)).await?;
                begin(need).await?;
                activate(&need.system.path, self.period).await
            }
            Act::Activate(target) => activate(target, self.period).await,
            Act::Reboot(target) => reboot(target).await,
            Act::Commit(need) => {
                let target = &need.system.path;
                let installed = async {
                    begin(need).await?;
                    install(target, Checks::Run).await
                };
                installed.await.map_err(|error| {
                    transient(format!(
                        "the host runs the new system, but a restart starts the old one until the boot entry \
                         of the new is written: {}",
                        Report::new(&error)
                    ))
                })?;
                keep(target).await
            }
            Act::End => keep(&host::systems().await?.runs).await,
            Act::GiveUp(why, undo) => give_up(why, undo).await,
        }
    }
}

fn transient(why: impl std::fmt::Display) -> Error {
    locket::schema::Error::Retry(why.to_string()).into()
}

async fn ran(command: locket::Command) -> Result<()> {
    Process::output(command).await?;
    Ok(())
}

/// Sets the profile to `system`, and installs its boot entry with `checks`.
async fn install(system: &StorePath, checks: Checks) -> Result<()> {
    ran(host::set_profile(system)).await?;
    ran(command::boot(system, checks)).await
}

async fn begin(need: &Need) -> Result<()> {
    locket::filesystem::write(RUN, TRIED, &[]).await?;
    host::begin(need).await
}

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

async fn reboot(target: &StorePath) -> Result<()> {
    let runs = host::systems().await?.runs;
    let rebooting = async {
        install(target, Checks::Run).await?;
        ran(command::reboot()).await
    };
    undone(rebooting.await, Undo::Install(runs)).await?;
    pending().await
}

/// Returns `made`, the result of a step of a trial, which is given up with `undo` if the step
/// failed for good.
async fn undone(made: Result<()>, undo: Undo) -> Result<()> {
    match made {
        Err(error) if !error.is_transient() => {
            give_up(&Report::new(&error).to_string(), &undo).await
        }
        made => made,
    }
}

async fn give_up(why: &str, undo: &Undo) -> Result<()> {
    let undone = async {
        match undo {
            Undo::Nothing => return Ok(()),
            Undo::Install(system) => return install(system, Checks::Skip).await,
            Undo::Revert => {
                // Either fails if the timer elapses first. Whether the host reverted is found
                // below.
                for command in command::revert() {
                    if let Err(error) = ran(command).await {
                        eprintln!("reverting: {}", Report::new(&error));
                    }
                }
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
    let installed = Process::output(command::installed()).await?;
    let version: StorePath = setting(VERSION)?;
    Ok(Host {
        replaced: installed.trim_ascii() != version.as_str().as_bytes(),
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

async fn boot(systems: &Systems) -> Result<Boot> {
    let job = Process::output(command::checking()).await?;
    if job.trim_ascii().is_empty() || locket::filesystem::read(RUN, CONFIRMED).await?.is_some() {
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

async fn restarts(target: &StorePath) -> Result<bool> {
    let (from, to) = (boots(CURRENT).await?, boots(target.as_str()).await?);
    Ok(boots::restarts(&from, &to).is_some())
}

/// Returns what `system`, a toplevel or a link to one, boots.
async fn boots(system: &str) -> Result<Boots> {
    let files = Process::output(command::boots(system)).await?;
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
        [bootspec, fstab] => boots::read(bootspec.as_deref(), fstab.as_deref()),
        _ => Err(Error::Invalid {
            what: "files of a system",
            value: files.into_owned(),
        }),
    }
}
