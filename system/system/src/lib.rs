//! `system`: switches a host to its declared system, and places the files that its services read. Beside that it
//! publishes the failures of its services, and its backups. A NixOS host has it as `nixos`, and a Mac as
//! `nix-darwin`.
//!
//! What a platform does its own way is the host's: `locket-trial` switches both. The component asks one
//! thing, whether systemd runs the host: then a boot may await its confirmation, a system may need one,
//! and the journal has what failed.

mod backup;
mod boots;
mod failures;
mod fetch;
mod files;
mod launchd;
mod trial;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::pin::pin;
use std::time::Duration;

use controller::{Change, Controller, Facts, Found, Permit, Resources};
use futures::future::{Either, select};
use host::store::{self, READLINK};
use host::{Error, Result};
use locket::controller::{FILE, Part, Target};
use locket::schema::nix::{Boots, STORE, SYSTEM, StorePath, Systems};
use locket::schema::setting::HOST;
use locket::schema::{self, Name};
use locket::{Command, Process, setting, sleep};
use serde::Serialize;
use wasip3::filesystem::types::ErrorCode;

use crate::boots::{BOOTSPEC, FSTAB};
use crate::fetch::{Need, fetch};
use crate::files::{Content, Files, Placed};

/// The system profile, which names the system the host boots.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the host runs, which an activation writes.
const CURRENT: &str = "/run/current-system";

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

controller::export!(Host::here()?, beside(setting(HOST)?));

struct Host {
    name: Name,
    period: Duration,
}

impl Host {
    fn here() -> locket::Result<Host> {
        Ok(Host {
            name: setting(HOST)?,
            period: Duration::from_secs(setting(CONFIRM_TIMEOUT)?),
        })
    }
}

/// Publishes the failures of the services of `host`, and its backups.
async fn beside(host: Name) -> Infallible {
    let systemd = locket::retry("asking whether systemd runs the host", systemd);
    match systemd.await {
        Ok(false) => launchd::publishing(host).await,
        Ok(true) | Err(_) => failures::publishing().await,
    }
}

/// Returns whether systemd runs the host, as `sd_booted(3)` tells it.
async fn systemd() -> locket::Result<bool> {
    match locket::filesystem::directory("/run/systemd/system").await {
        Ok(_) => Ok(true),
        Err(locket::Error::Filesystem {
            code: ErrorCode::NoEntry,
            ..
        }) => Ok(false),
        Err(error) => Err(error),
    }
}

/// What a declaration wants of a host.
#[derive(Debug, Default, PartialEq)]
struct Wanted {
    /// `None` where the host runs its image.
    system: Option<Need>,
    /// What the system boots, where the declaration says it.
    boots: Option<Boots>,
    files: Files,
}

impl Wanted {
    /// Returns what `part` wants of `host`.
    async fn of(part: &Part, host: &Name) -> Result<Wanted> {
        let resources = part.resources()?.remove(host.as_str());
        let mut resources = resources.unwrap_or_default();
        let target = resources.remove(SYSTEM).map(serde_json::from_value);
        let target: Option<Target> = target.transpose().map_err(|error| {
            let why = format!("the settings of `{SYSTEM}` do not decode: {error}");
            schema::Error::Reject(why)
        })?;
        let (system, boots) = target
            .map(|target| (Need::of(&target, part.serial), target.boots))
            .unzip();
        let sealed = resources.into_keys();
        let sealed = sealed.filter_map(|name| Some(name.strip_prefix(FILE)?.to_owned()));
        Ok(Wanted {
            system,
            boots: boots.flatten(),
            files: files::wanted(sealed).await?,
        })
    }
}

/// What is found of a resource of a host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
enum State {
    System {
        #[serde(flatten)]
        systems: Systems,
        /// What the system boots that the host runs.
        #[serde(skip)]
        boots: Box<Boots>,
    },
    Boot(Boot),
    File(Placed),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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

#[derive(Debug, Clone)]
enum Step {
    Write(String, Content),
    Remove(String),
    /// Waits until another host answers.
    Reach,
    /// Confirms the boot.
    Confirm,
    Fetch(Need),
    Switch(Need),
}

impl Controller for Host {
    type Place = ();
    type Wanted = Wanted;
    type State = State;
    type Step = Step;

    async fn wanted(&self, part: &Part, _: &Facts) -> schema::Result<BTreeMap<String, Wanted>> {
        let wanted = Wanted::of(part, &self.name).await?;
        Ok([(self.name.to_string(), wanted)].into())
    }

    async fn open(&self, _: &str) -> schema::Result<()> {
        Ok(())
    }

    async fn find(&self, _: &(), wanted: &Wanted) -> schema::Result<Resources<State>> {
        let systems = trial::found().await?;
        let mut found = Resources::new();
        let mut boots = Box::default();
        if systemd().await.map_err(Error::from)? {
            let boot = State::Boot(boot(&systems).await?);
            found.insert(BOOT.to_owned(), Found::ours(boot));
            boots = Box::new(self::boots(CURRENT).await?);
        }
        let system = State::System { systems, boots };
        found.insert(SYSTEM.to_owned(), Found::ours(system));
        let files = files::find(&wanted.files).await?.into_iter();
        found.extend(files.map(|(name, placed)| (name, Found::ours(State::File(placed)))));
        Ok(found)
    }

    /// Returns the files, the confirmation of the boot, and then the switch, so that a system starts
    /// with what it needs. While a boot awaits another host's answer its system does too, and no other
    /// is tried.
    fn plan(wanted: &Wanted, found: &Resources<State>) -> Vec<Change<State, Step>> {
        let state = |name: &str| found.get(name).map(|found| &found.state);
        let mut changes = files::plan(&wanted.files, found);
        let confirm = match state(BOOT) {
            Some(State::Boot(Boot::Tried)) => vec![Step::Reach, Step::Confirm],
            Some(State::Boot(Boot::Kept)) => vec![Step::Confirm],
            _ => Vec::new(),
        };
        if !confirm.is_empty() {
            let to = State::Boot(Boot::Confirmed);
            changes.push(Change::to(BOOT, to, confirm.clone()));
        }
        let (Some(need), Some(State::System { systems, boots })) = (&wanted.system, state(SYSTEM))
        else {
            return changes;
        };
        let target = &need.system.path;
        if *systems == Systems::of(target) {
            return changes;
        }
        let begins = systems.begins(target);
        let fetch = begins.then(|| Step::Fetch(need.clone()));
        let steps = fetch.into_iter().chain(confirm);
        let steps = steps.chain([Step::Switch(need.clone())]).collect();
        let to = State::System {
            systems: Systems::of(target),
            boots: boots.clone(),
        };
        let switch = Change::to(SYSTEM, to, steps);
        if !begins {
            changes.push(switch);
            return changes;
        }
        let next = wanted.boots.as_ref();
        let switch = switch.restarting(next.and_then(|next| boots::restarts(boots, next)));
        let refused = systems.refused.as_ref();
        // The host gave the system up for the same declaration.
        let refused = refused.filter(|it| (it.serial, &it.system) == (need.serial, target));
        changes.push(match refused {
            Some(refusal) => switch.refused(&refusal.why),
            None => switch,
        });
        changes
    }

    async fn make(&self, _: &(), step: &Step, _: &Permit) -> schema::Result<()> {
        match step {
            Step::Write(path, content) => files::place(path, content).await?,
            Step::Remove(path) => files::remove(path).await?,
            Step::Reach => {
                let answered = pin!(locket::answered());
                match select(answered, pin!(sleep(self.period))).await {
                    Either::Left((answered, _)) => answered?,
                    Either::Right(_) => {
                        let why = "no other host of the locket answers".to_owned();
                        return Err(schema::Error::Retry(why));
                    }
                }
            }
            Step::Confirm => locket::filesystem::write(RUN, CONFIRMED, &[]).await?,
            Step::Fetch(need) => fetch(need).await?,
            Step::Switch(need) => {
                let restarts = systemd().await? && {
                    let next = boots(need.system.path.as_str()).await?;
                    boots::restarts(&boots(CURRENT).await?, &next).is_some()
                };
                trial::switch(need, restarts).await?;
            }
        }
        Ok(())
    }
}

/// Returns the system that the host runs, and the one that its profile names.
async fn links() -> Result<[StorePath; 2]> {
    let read = Command::new(READLINK, ["-f", CURRENT, PROFILE]);
    let printed = Process::output(read).await?;
    store::paths(&printed)?
        .try_into()
        .map_err(|_| Error::Invalid {
            what: "links",
            value: String::from_utf8_lossy(&printed).into_owned(),
        })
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
