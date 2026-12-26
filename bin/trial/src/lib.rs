//! `locket-trial`: switches a host to another system, and goes back from one in which no other host of the
//! locket answers it in time.
//!
//! It runs beside `locketd`, which an activation may restart. The host's controller asks for a system, and says
//! that another host has answered; the program activates the system, waits for that, and keeps the system or goes
//! back ([`schema::trial`]). It writes each step before it begins, and what it is asked for stays as it is. So
//! whatever ends it, the program that the host then starts finds a switch that has not ended, and goes back.
//!
//! [`run`] does it on a [`Host`], and `next` decides.

use std::io::{self, Write as _};
use std::path::Path;
use std::time::Duration;

use atomic_write_file::AtomicWriteFile;
use schema::nix::StorePath;
use schema::trial::{ANSWERED, ASKED, Asked, KEPT, SWITCH, Stage, Trial};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::time::{Instant, sleep, timeout};

/// How a host's platform switches. What fails says why.
pub trait Host {
    /// Returns the system that the host runs.
    fn runs(&self) -> impl Future<Output = io::Result<StorePath>> + Send;

    /// Returns the system that the host's profile names.
    fn named(&self) -> impl Future<Output = io::Result<StorePath>> + Send;

    /// Waits until no activation runs that somebody else began.
    fn idle(&self) -> impl Future<Output = Result<(), String>> + Send;

    /// Activates `system`, once no activation runs that this program or one before it began. It ends where the future
    /// is dropped.
    fn activate(&self, system: &StorePath) -> impl Future<Output = Result<(), String>> + Send;

    /// Has the host boot `system` from now on.
    fn keep(&self, system: &StorePath) -> impl Future<Output = Result<(), String>> + Send;

    /// Restarts the host, which ends the program.
    fn restart(&self) -> impl Future<Output = Result<(), String>> + Send;
}

/// The wait before a file is read again.
const POLL: Duration = Duration::from_secs(1);

/// The wait before what failed is tried again.
const AGAIN: Duration = Duration::from_secs(60);

const UNCONFIRMED: &str = "switch not confirmed before the timeout; reverted";

/// What the program finds as it looks.
#[derive(Debug, Clone, Copy)]
struct Seen<'a> {
    runs: &'a StorePath,
    /// The system that the host's profile names.
    boots: &'a StorePath,
    asked: Option<&'a Asked>,
    /// The system in which another host has answered.
    answered: Option<&'a StorePath>,
    /// How long ago the activation ended, if this program made it.
    since: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Act {
    /// Writes that the switch is so far.
    Write(Trial),
    Activate,
    /// Has the host boot the system, and restarts into it.
    Install,
    Keep,
    /// Activates the system before, and has the host boot that, for this reason.
    Revert(String),
    Wait,
    /// Nothing is left to do.
    Rest,
}

/// Returns what to do about `trial`, the last switch, where a system that nobody answers is reverted after `limit`.
///
/// A system to which the host was switched by hand has nothing to go back to: it waits for its answer without
/// end. So does one into which the host restarted, as the boot itself is counted.
fn next(trial: Option<&Trial>, seen: &Seen<'_>, limit: Duration) -> Act {
    let begin = |asked: &Asked, from: &StorePath| {
        Act::Write(Trial {
            asked: asked.clone(),
            from: from.clone(),
            stage: Stage::Begun,
        })
    };
    let Some(trial) = trial else {
        return seen
            .asked
            .map_or(Act::Rest, |asked| begin(asked, seen.runs));
    };
    let Trial { asked, from, stage } = trial;
    let to = |stage| {
        Act::Write(Trial {
            stage,
            ..trial.clone()
        })
    };
    let system = &asked.system;
    let another = seen.asked.filter(|another| !another.is(asked));
    match stage {
        Stage::Ended(why) => {
            // A kept system that the host does not both run and boot, as where a person put it back, is switched to
            // again.
            let again = why.is_none() && [seen.runs, seen.boots] != [system; 2];
            let asked = if again { seen.asked } else { another };
            return asked.map_or(Act::Rest, |asked| begin(asked, seen.runs));
        }
        Stage::Reverting(why) => return Act::Revert(why.clone()),
        // This program would have written how it ended.
        Stage::Activating | Stage::Other(_) => return to(Stage::Reverting(interrupted(from))),
        Stage::Begun | Stage::Waiting | Stage::Restarting | Stage::Keeping(_) => {}
    }
    if let Some(another) = another.filter(|another| another.system != *system) {
        return begin(another, from);
    }
    let by_hand = from == system;
    // What ends a switch ends it for the declaration that began it. A newer one goes on with it otherwise.
    if *stage != Stage::Begun {
        if seen.runs != system {
            return to(match seen.runs == from {
                true => Stage::Reverting(interrupted(from)),
                false => Stage::Ended(Some(format!("host is running `{}` instead", seen.runs))),
            });
        }
        if *stage == Stage::Waiting && !by_hand && seen.answered != Some(system) {
            match seen.since {
                None => return to(Stage::Reverting(interrupted(from))),
                Some(since) if since >= limit => {
                    return to(Stage::Reverting(UNCONFIRMED.to_owned()));
                }
                Some(_) => {}
            }
        }
    }
    if let Some(asked) = another {
        return Act::Write(Trial {
            asked: asked.clone(),
            ..trial.clone()
        });
    }
    if *stage == Stage::Begun {
        return match (seen.runs == system, asked.restarts) {
            (true, _) => to(Stage::Waiting),
            (false, true) => Act::Install,
            (false, false) => Act::Activate,
        };
    }
    match stage {
        Stage::Keeping(_) => Act::Keep,
        _ if seen.answered == Some(system) => to(Stage::Keeping(None)),
        _ => Act::Wait,
    }
}

fn interrupted(from: &StorePath) -> String {
    format!("host restarted while it switched, and runs `{from}` until the next deploy")
}

/// Does what is asked for in `folder` on `host`, until nothing is left to do. Another host must have answered within
/// `limit` of an activation, and each thing that the host does ends within it.
///
/// # Errors
///
/// Fails if a file cannot be read or written, or the system that runs is not known.
pub async fn run(host: &impl Host, folder: &Path, limit: Duration) -> io::Result<()> {
    let mut activated: Option<Instant> = None;
    loop {
        let trial: Option<Trial> = read(folder, SWITCH)?;
        let (runs, boots) = (host.runs().await?, host.named().await?);
        let (asked, answered) = (read::<Asked>(folder, ASKED)?, read(folder, ANSWERED)?);
        let seen = Seen {
            runs: &runs,
            boots: &boots,
            asked: asked.as_ref(),
            answered: answered.as_ref(),
            since: activated.map(|activated| activated.elapsed()),
        };
        let (act, trial) = match (next(trial.as_ref(), &seen, limit), trial) {
            (Act::Write(trial), _) => {
                // The answer is to the switch before.
                if trial.stage == Stage::Begun {
                    remove(folder, ANSWERED)?;
                }
                write(folder, SWITCH, &trial)?;
                continue;
            }
            (Act::Rest, _) | (_, None) => return Ok(()),
            (Act::Wait, _) => {
                sleep(POLL).await;
                continue;
            }
            (act, Some(trial)) => (act, trial),
        };
        let (system, from) = (&trial.asked.system, &trial.from);
        let is = |stage| {
            let trial = Trial {
                stage,
                ..trial.clone()
            };
            write(folder, SWITCH, &trial)
        };
        if matches!(act, Act::Activate | Act::Install) && boots != *from {
            // As after a boot that went back to the entry before. The host boots `from` if the switch is cut off, and
            // the system then has an entry of its own, whose one try is not used.
            if let Err(why) = within(limit, host.keep(from)).await {
                eprintln!("failed to have the host boot `{from}`: {why}");
            }
        }
        match act {
            Act::Activate => {
                if let Err(why) = host.idle().await {
                    is(Stage::Ended(Some(why)))?;
                    continue;
                }
                is(Stage::Activating)?;
                let ended = within(limit, host.activate(system)).await;
                activated = Some(Instant::now());
                is(match ended {
                    Ok(()) => Stage::Waiting,
                    Err(why) => Stage::Reverting(format!("activation failed: {why}")),
                })?;
            }
            Act::Install => match within(limit, host.keep(system)).await {
                Err(why) => is(Stage::Reverting(why))?,
                Ok(()) => {
                    is(Stage::Restarting)?;
                    if let Err(why) = host.restart().await {
                        is(Stage::Reverting(why))?;
                    }
                }
            },
            Act::Keep => match within(limit, host.keep(system)).await {
                Ok(()) => {
                    atomic(folder, KEPT, system.as_str().as_bytes())?;
                    is(Stage::Ended(None))?;
                }
                Err(why) => {
                    is(Stage::Keeping(Some(why)))?;
                    sleep(AGAIN).await;
                }
            },
            Act::Revert(why) => {
                let went = within(limit, host.activate(from)).await;
                if host.runs().await? != *from {
                    eprintln!("failed to go back to `{from}`, and tries again: {went:?}");
                    sleep(AGAIN).await;
                    continue;
                }
                let kept = within(limit, host.keep(from)).await;
                is(Stage::Ended(Some(match went.and(kept) {
                    Ok(()) => why,
                    Err(error) => format!("{why}; revert failed: {error}"),
                })))?;
            }
            Act::Write(_) | Act::Wait | Act::Rest => {}
        }
    }
}

/// Does `step` of a host, which fails once `limit` is over.
async fn within(
    limit: Duration,
    step: impl Future<Output = Result<(), String>>,
) -> Result<(), String> {
    let ended = timeout(limit, step).await;
    ended.unwrap_or_else(|_| Err(format!("it did not end within {} s", limit.as_secs())))
}

/// Returns what the file `name` of `folder` holds, or `None` if there is none.
fn read<T: DeserializeOwned>(folder: &Path, name: &str) -> io::Result<Option<T>> {
    let path = folder.join(name);
    let read = match fs_err::read(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        read => read?,
    };
    let read = serde_json::from_slice(&read);
    read.map(Some).map_err(|error| {
        let why = format!("failed to read `{}`: {error}", path.display());
        io::Error::new(io::ErrorKind::InvalidData, why)
    })
}

fn write(folder: &Path, name: &str, value: &impl Serialize) -> io::Result<()> {
    atomic(folder, name, &serde_json::to_vec(value)?)
}

fn atomic(folder: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut file = AtomicWriteFile::open(folder.join(name))?;
    file.write_all(bytes)?;
    file.commit()
}

fn remove(folder: &Path, name: &str) -> io::Result<()> {
    match fs_err::remove_file(folder.join(name)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
