//! `nixos`: switches a NixOS host to its declared system, confirms its boot, and places its files.
//! Beside that it publishes the failures of its units.

mod boots;
mod failures;

use std::collections::BTreeMap;
use std::pin::pin;
use std::time::Duration;

use controller::{Change, Controller, Facts, Permit, Resources};
use futures::future::{Either, select};
use host::store::READLINK;
use host::{CURRENT, Error, Need, Result, State, Step, Wanted, trial};
use locket::schema::nix::{Boots, NIXOS, STORE, SYSTEM, Systems};
use locket::schema::setting::HOST;
use locket::schema::{self, Name};
use locket::{Command, Declared, Process, setting, sleep};

use crate::boots::{BOOTSPEC, FSTAB};

const BOOT: &str = "boot";

const RUN: &str = "/run/locket";

/// The file in [`RUN`] that confirms this boot.
const CONFIRMED: &str = "confirmed";

/// Holds back `boot-complete.target`, after which systemd marks a boot as good, until the file
/// [`CONFIRMED`] is there. systemd-boot counts each entry for one boot: where the file does not
/// come, this service restarts the host, which then boots the entry before.
const CHECK: &str = "locket-boot-check.service";

/// The setting that is the seconds in which another host must answer: also the longest that [`CHECK`] waits.
const CONFIRM_TIMEOUT: &str = "confirm-timeout";

controller::export!(Nixos::here()?, failures::publishing());

struct Nixos {
    host: Name,
    period: Duration,
}

impl Nixos {
    fn here() -> locket::Result<Nixos> {
        Ok(Nixos {
            host: setting(HOST)?,
            period: Duration::from_secs(setting(CONFIRM_TIMEOUT)?),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(untagged)]
enum Own {
    System {
        #[serde(flatten)]
        systems: Systems,
        /// What the system boots that the host runs.
        #[serde(skip)]
        boots: Box<Boots>,
    },
    Boot(Boot),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum Boot {
    /// It is confirmed, or needs no confirmation.
    Confirmed,
    /// It awaits its confirmation, and runs the system that the host last kept. Its entry is counted too, and
    /// first booted whenever the host restarts, which may be while every other host is away.
    Kept,
    /// It awaits its confirmation, and another host must answer first.
    Tried,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Act {
    Reach,
    Confirm,
    Switch(Need),
}

impl Controller for Nixos {
    type Place = ();
    type Wanted = Wanted;
    type State = State<Own>;
    type Step = Step<Act>;

    async fn wanted(
        &self,
        declared: &Declared,
        _: &Facts,
    ) -> schema::Result<BTreeMap<String, Wanted>> {
        let wanted = Wanted::of(declared, &NIXOS, &self.host).await?;
        Ok([(self.host.to_string(), wanted)].into())
    }

    async fn open(&self, _: &str) -> schema::Result<()> {
        Ok(())
    }

    async fn find(&self, _: &(), wanted: &Wanted) -> schema::Result<Resources<State<Own>>> {
        let systems = trial::found().await?;
        let boot = boot(&systems).await?;
        let boots = Box::new(boots(CURRENT).await?);
        let own = [
            (SYSTEM, Own::System { systems, boots }),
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
        let (Some(need), Some(Own::System { systems, boots })) = (&wanted.system, own(SYSTEM))
        else {
            return changes;
        };
        let to = wanted.boots.as_ref();
        let to = to.filter(|_| systems.begins(&need.system.path));
        let restarts = to.and_then(|to| boots::restarts(boots, to));
        let to = State::Own(Own::System {
            systems: Systems::of(&need.system.path),
            boots: boots.clone(),
        });
        let acts = confirm.into_iter().chain([Act::Switch(need.clone())]);
        let switch = host::switch(need, systems, to, acts.map(Step::Own));
        changes.extend(switch.map(|switch| switch.restarting(restarts)));
        changes
    }

    async fn make(&self, _: &(), step: &Step<Act>, _: &Permit) -> schema::Result<()> {
        match host::make(step).await? {
            None => {}
            Some(Act::Reach) => {
                let answered = pin!(locket::answered());
                match select(answered, pin!(sleep(self.period))).await {
                    Either::Left((answered, _)) => answered?,
                    Either::Right(_) => {
                        let why = "no other host of the locket answers".to_owned();
                        return Err(schema::Error::Retry(why));
                    }
                }
            }
            Some(Act::Confirm) => locket::filesystem::write(RUN, CONFIRMED, &[]).await?,
            Some(Act::Switch(need)) => {
                let (from, to) = (
                    boots(CURRENT).await?,
                    boots(need.system.path.as_str()).await?,
                );
                let restarts = boots::restarts(&from, &to).is_some();
                trial::switch(need, restarts, &NIXOS).await?;
            }
        }
        Ok(())
    }
}

async fn boot(systems: &Systems) -> Result<Boot> {
    // systemd queues the check's job with the boot.
    let checking = ["show", "--property=Job", "--value", CHECK];
    let job = Process::output(Command::new("systemctl", checking)).await?;
    if job.trim_ascii().is_empty() || locket::filesystem::read(RUN, CONFIRMED).await?.is_some() {
        return Ok(Boot::Confirmed);
    }
    let kept = trial::kept().await?;
    // A system that was kept once, and is tried again, is judged again.
    let tried = systems.tries.as_ref() == Some(&systems.runs);
    Ok(match kept.as_ref() == Some(&systems.runs) && !tried {
        true => Boot::Kept,
        false => Boot::Tried,
    })
}

/// Returns what `system`, a toplevel or a link to one, boots.
async fn boots(system: &str) -> Result<Boots> {
    // A line for each file: the path that it resolves to, whether or not it exists.
    let files = [BOOTSPEC, FSTAB].map(|file| format!("{system}/{file}"));
    let read = Command::new(READLINK, ["-m".to_owned()].into_iter().chain(files));
    let files = Process::output(read).await?;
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
