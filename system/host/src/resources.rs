//! The host's files, and the record of a switch, which `nixos` and `nix-darwin` make
//! alike. A switch can restart the component that makes it, or the host, while the database is
//! away, so the host says itself what it tries: the file `TRIAL` is there from before a switch
//! until the host has committed to the system. A system that it gave up stays named there, with the
//! reason.

use controller::{Change, Found, Resources};
use locket::filesystem::directory;
use locket::schema::Name;
use locket::schema::declaration::System;
use locket::schema::nix::{Boots, Refusal, StorePath, Systems};
use locket::{Command, Declared, Process};
use serde::{Deserialize, Serialize};
use wasip3::filesystem::types::ErrorCode;

use crate::error::failed;
use crate::files::{self, Content, Files, Placed};
use crate::store::{self, READLINK};
use crate::{Error, Need, Result, derivation, fetch, system};

pub(crate) const STATE: &str = "/state";

const TRIAL: &str = "trial";

/// The system profile, which names the system the host boots.
pub const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the host runs, which an activation writes.
pub const CURRENT: &str = "/run/current-system";

const NIX_ENV: &str = "nix-env";

/// What a declaration wants of a host.
#[derive(Debug, Default, PartialEq)]
pub struct Wanted {
    /// `None` where the host runs its image.
    pub system: Option<Need>,
    /// What the system boots, where the declaration says it.
    pub boots: Option<Boots>,
    files: Files,
}

/// What is found of a resource of a host. `S` is what a platform finds of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum State<S> {
    Own(S),
    File(Placed),
}

/// A step that changes a host. `A` is a step of its platform's own.
#[derive(Debug)]
pub enum Step<A> {
    Own(A),
    Fetch(Need),
    Write(String, Content),
    Remove(String),
}

impl Wanted {
    /// Returns what `declared` wants of `host`, on which `controller` runs.
    pub async fn of(declared: &Declared, controller: &Name, host: &Name) -> Result<Wanted> {
        let declaration = &declared.declaration;
        let need = |system: System, resource, own| Need {
            system,
            resource,
            own,
            builder: declaration.builder.clone(),
            serial: declaration.serial,
        };
        let own = declaration.builds_own(host);
        let built = if own { derivation(host) } else { system(host) };
        let declares = declaration.hosts.get(host);
        let named = declares.and_then(|host| host.system.clone());
        Ok(Wanted {
            system: named.map(|system| need(system, built, own)),
            boots: declares.and_then(|host| host.boots.clone()),
            files: files::wanted(declared, controller, host).await?,
        })
    }
}

/// Returns the files of the host, and each resource of `own`.
pub async fn find<S>(
    wanted: &Wanted,
    own: impl IntoIterator<Item = (&'static str, S)>,
) -> Result<Resources<State<S>>> {
    let own = own.into_iter();
    let own = own.map(|(name, state)| (name.to_owned(), State::Own(state)));
    let files = files::find(&wanted.files).await?.into_iter();
    let files = files.map(|(name, placed)| (name, State::File(placed)));
    let resources = own.chain(files);
    Ok(resources
        .map(|(name, state)| (name, Found::ours(state)))
        .collect())
}

/// Returns the changes to the files of a host.
pub fn files<S, A>(wanted: &Wanted, found: &Resources<State<S>>) -> Vec<Change<State<S>, Step<A>>> {
    files::plan(&wanted.files, found)
}

/// Makes `step` on the host, or returns the platform's own step.
pub async fn make<A>(step: &Step<A>) -> Result<Option<&A>> {
    match step {
        Step::Own(own) => return Ok(Some(own)),
        Step::Fetch(need) => fetch(need).await?,
        Step::Write(path, content) => files::place(path, content).await?,
        Step::Remove(path) => files::remove(path).await?,
    }
    Ok(None)
}

#[derive(Debug, Serialize, Deserialize)]
struct Trial {
    serial: u64,
    system: StorePath,
    /// Why the host gave the system up, or `None` while it tries it.
    ended: Option<String>,
}

async fn trial() -> Result<Option<Trial>> {
    let trial = locket::filesystem::read(STATE, TRIAL).await?;
    Ok(trial.and_then(|trial| serde_json::from_slice(&trial).ok()))
}

async fn try_on(trial: &Trial) -> Result<()> {
    let trial = serde_json::to_vec(trial).expect("a trial serializes to JSON");
    Ok(locket::filesystem::write(STATE, TRIAL, &trial).await?)
}

/// Records that the host tries the system that `need` names, before anything of it changes.
pub async fn begin(need: &Need) -> Result<()> {
    let trial = Trial {
        serial: need.serial,
        system: need.system.path.clone(),
        ended: None,
    };
    try_on(&trial).await
}

/// Records that the host tries no system any more.
pub async fn end() -> Result<()> {
    let directory = directory(STATE).await?;
    match directory.unlink_file_at(TRIAL.to_owned()).await {
        Ok(()) | Err(ErrorCode::NoEntry) => Ok(()),
        Err(code) => Err(failed("remove", format!("{STATE}/{TRIAL}"), code)),
    }
}

/// Records that the host gave up the system that it tries, and returns the error that says so.
pub async fn give_up(why: String) -> Error {
    let recorded = async {
        if let Some(trial) = trial().await? {
            let ended = Some(why.clone());
            try_on(&Trial { ended, ..trial }).await?;
        }
        Ok(())
    };
    match recorded.await {
        Ok(()) => Error::GivenUp(why),
        Err(error) => error,
    }
}

/// Returns `change`, refused if the host gave up the system that `need` names for the same
/// declaration.
pub fn unless_refused<S, A>(
    change: Change<State<S>, Step<A>>,
    need: &Need,
    found: &Systems,
) -> Change<State<S>, Step<A>> {
    match &found.refused {
        Some(Refusal {
            serial,
            system,
            why,
        }) if (*serial, system) == (need.serial, &need.system.path) => change.refused(why),
        _ => change,
    }
}

/// Returns the system that the host runs, and the one that its profile names.
pub(crate) async fn links() -> Result<[StorePath; 2]> {
    let read = Command::new(READLINK, ["-f", CURRENT, PROFILE]);
    let printed = Process::output(read).await?;
    store::paths(&printed)?
        .try_into()
        .map_err(|_| Error::Invalid {
            what: "links",
            value: String::from_utf8_lossy(&printed).into_owned(),
        })
}

/// Returns the systems of the host.
pub async fn systems() -> Result<Systems> {
    let [runs, boots] = links().await?;
    let (mut tries, mut began, mut refused) = (None, None, None);
    if let Some(Trial {
        serial,
        system,
        ended,
    }) = trial().await?
    {
        match ended {
            None => (tries, began) = (Some(system), Some(serial)),
            Some(why) => {
                refused = Some(Refusal {
                    serial,
                    system,
                    why,
                });
            }
        }
    }
    Ok(Systems {
        runs,
        boots,
        tries,
        began,
        refused,
    })
}

/// Returns the command that sets the system profile to `system`, which must be in the store.
pub fn set_profile(system: &StorePath) -> Command {
    Command::new(NIX_ENV, ["--profile", PROFILE, "--set", system.as_str()])
}

/// The state of a systemd unit or a launchd job that a switch runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Unit {
    #[default]
    Inactive,
    /// Running, starting or stopping, or a timer that is set.
    Active,
    /// Its last run failed, for this reason of the service manager's.
    Failed(String),
}

impl Unit {
    /// Returns why the unit failed, if it did: the last lines of its file `log` in
    /// [`LOGS`](crate::log::LOGS), or the service manager's reason where it has none.
    pub async fn failure(self, log: &str) -> Result<Option<String>> {
        let Unit::Failed(result) = self else {
            return Ok(None);
        };
        let lines = crate::log::last(log).await?;
        Ok(Some(if lines.is_empty() { result } else { lines }))
    }
}
