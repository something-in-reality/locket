//! A host's switch, which the program `locket-trial` makes beside `locketd` ([`schema::trial`]). The controller
//! asks for a system and starts the program, and says that another host has answered. The controller that says
//! so is the one of the new system.
//!
//! [`schema::trial`]: locket::schema::trial

use std::pin::pin;
use std::time::Duration;

use futures::future::{Either, select};
use host::store::READLINK;
use host::{Error, Result};
use locket::schema::Name;
use locket::schema::nix::{Refusal, StorePath, Systems, tail};
use locket::schema::setting::{COMPONENT, VERSION};
use locket::schema::trial::{ANSWERED, ASKED, Asked, KEPT, Stage, TRIAL, Trial};
use locket::{Command, Process, setting, sleep};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::fetch::Need;
use crate::files::masked;
use crate::{CURRENT, links};

/// The component's folder.
const STATE: &str = "/state";

/// The program of the system that runs that starts `locket-trial`, unless it runs.
const TRY: &str = "etc/locket/try";

const POLL: Duration = Duration::from_secs(1);

/// The polls after which the program is started again, should it not run.
const STARTS: u32 = 30;

/// Returns the systems of the host.
pub(crate) async fn found() -> Result<Systems> {
    let [runs, boots] = links().await?;
    let found = Systems {
        tries: None,
        refused: None,
        runs,
        boots,
    };
    Ok(match read::<Trial>(TRIAL).await? {
        Some(Trial {
            asked: Asked { serial, system, .. },
            stage: Stage::Ended(Some(why)),
            ..
        }) => Systems {
            refused: Some(Refusal {
                serial,
                system,
                why: told(&why).await,
            }),
            ..found
        },
        Some(Trial { asked, stage, .. }) if !matches!(stage, Stage::Ended(_)) => Systems {
            tries: Some(asked.system),
            ..found
        },
        _ => found,
    })
}

/// Returns the system that the host last kept.
pub(crate) async fn kept() -> Result<Option<StorePath>> {
    let kept = locket::filesystem::read(STATE, KEPT).await?;
    Ok(kept.and_then(|kept| String::from_utf8_lossy(&kept).parse().ok()))
}

/// Switches the host to the system that `need` names, by a restart if it `restarts`, and returns once the host
/// keeps it. Only the version of the component that the system has may say that the host is answered.
pub(crate) async fn switch(need: &Need, restarts: bool) -> Result<()> {
    let system = &need.target.system.path;
    let asked = Asked {
        serial: need.serial,
        system: system.clone(),
        restarts,
    };
    write(ASKED, &asked).await?;
    for poll in 0_u32.. {
        let done = read::<Asked>(ASKED).await?.is_none();
        let trial = read::<Trial>(TRIAL).await?;
        let trial = trial.filter(|trial| trial.asked == asked);
        match trial.map(|trial| trial.stage) {
            Some(Stage::Ended(None)) if done => break,
            Some(Stage::Ended(Some(why))) if done => return Err(Error::GivenUp(told(&why).await)),
            Some(Stage::Keeping(Some(why))) => {
                let why = told(&why).await;
                let why = format!(
                    "the host runs the new system, but a restart starts the old one until the boot entry of \
                     the new is written: {why}"
                );
                return Err(locket::schema::Error::Retry(why).into());
            }
            Some(Stage::Waiting | Stage::Restarting)
                if links().await?[0] == *system && installed().await? =>
            {
                answer(system).await?;
            }
            _ => {}
        }
        if poll.is_multiple_of(STARTS) {
            let start = format!("{CURRENT}/{TRY}");
            Process::output(Command::new(start, Vec::<String>::new())).await?;
        }
        sleep(POLL).await;
    }
    Ok(())
}

/// Returns whether the system that the host runs has this version of the component. Another takes over once it
/// starts.
async fn installed() -> Result<bool> {
    let component: Name = setting(COMPONENT)?;
    let file = format!("{CURRENT}/etc/locket/components/{component}.json");
    let installed = Process::output(Command::new(READLINK, ["-f".to_owned(), file])).await?;
    let version: StorePath = setting(VERSION)?;
    Ok(installed.trim_ascii() == version.as_str().as_bytes())
}

/// Waits until another host of the locket has answered, and says so, unless the switch goes on before.
async fn answer(system: &StorePath) -> Result<()> {
    let over = async {
        loop {
            sleep(POLL).await;
            let trial = read::<Trial>(TRIAL).await?;
            let waits = trial.is_some_and(|trial| {
                trial.asked.system == *system
                    && matches!(trial.stage, Stage::Waiting | Stage::Restarting)
            });
            if !waits {
                return Ok(());
            }
        }
    };
    match select(pin!(locket::answered()), pin!(over)).await {
        Either::Left((answered, _)) => {
            answered?;
            write(ANSWERED, system).await
        }
        Either::Right((over, _)) => over,
    }
}

/// Returns `why`, what a program wrote, as it may be told.
async fn told(why: &str) -> String {
    masked(&tail(why.lines())).await
}

async fn read<T: DeserializeOwned>(name: &str) -> Result<Option<T>> {
    let read = locket::filesystem::read(STATE, name).await?;
    // A file of another release is none.
    Ok(read.and_then(|read| serde_json::from_slice(&read).ok()))
}

async fn write(name: &str, value: &impl Serialize) -> Result<()> {
    let value = serde_json::to_vec(value).expect("what is asked serializes to JSON");
    Ok(locket::filesystem::write(STATE, name, &value).await?)
}
