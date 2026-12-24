//! The host's files, its apps, and the record of a switch, which `nixos` and `nix-darwin` make
//! alike. A switch can restart the component that makes it, or the host, while the database is
//! away, so the host says itself what it tries: the file `TRIAL` is there from before a switch
//! until the host has committed to the system. A system that it gave up stays named there, with the
//! reason.

use std::collections::BTreeMap;

use controller::{Change, Found, Things};
use locket::filesystem::directory;
use locket::schema::Name;
use locket::schema::declaration::System;
use locket::schema::nix::{Boots, Kept, Refusal, StorePath, Systems};
use locket::{Command, Declared, Process};
use serde::{Deserialize, Serialize};
use wasip3::filesystem::types::ErrorCode;

use crate::buckets::Buckets;
use crate::error::failed;
use crate::files::{self, Content, Files, Placed};
use crate::store::{self, READLINK};
use crate::{APP, Error, Need, Result, app, derivation, fetch, system};

const STATE: &str = "/state";

const TRIAL: &str = "trial";

/// The system profile, which names the system the host boots.
pub const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the host runs, which an activation writes.
pub const CURRENT: &str = "/run/current-system";

const NIX_ENV: &str = "nix-env";

/// What a declaration wants of a host.
#[derive(Debug, Default)]
pub struct Wanted {
    /// `None` where the host runs its image.
    pub system: Option<Need>,
    /// What the system boots, where the declaration says it.
    pub boots: Option<Boots>,
    /// Each app of the host, by the name of its thing. `None` where another release made the newest
    /// declaration, of which only the envelope is read: the host keeps the apps that it has.
    apps: Option<BTreeMap<String, Need>>,
    files: Files,
}

/// What is found of a thing of a host. `S` is what a platform finds of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum State<S> {
    Own(S),
    App(Kept),
    File(Placed),
}

/// A step that changes a host. `A` is a step of its platform's own.
#[derive(Debug)]
pub enum Step<A> {
    Own(A),
    Fetch(Need),
    Keep(String, StorePath),
    Drop(String),
    Write(String, Content),
    Remove(String),
}

impl Wanted {
    /// Returns what `declared` wants of `host`, on which `controller` runs.
    pub async fn of(
        declared: &Declared,
        controller: &Name,
        host: &Name,
        buckets: &Buckets,
    ) -> Result<Wanted> {
        let declaration = &declared.declaration;
        let need = |system: System, thing, own| Need {
            system,
            thing,
            own,
            builder: declaration.builder.clone(),
            serial: declared.envelope.serial,
        };
        let own = declaration.builds_own(host);
        let built = if own { derivation(host) } else { system(host) };
        let named = declared.envelope.systems.get(host);
        let components = declaration.components.iter();
        let apps = components.filter(|(_, component)| component.runs_on(host));
        let apps = apps.filter_map(|(name, component)| {
            let system = System::from(component.built()?);
            Some((app(name), need(system, app(name), false)))
        });
        let readable = !declared.by_another_release();
        let boots = declaration.hosts.get(host).filter(|_| readable);
        Ok(Wanted {
            system: named.map(|system| need(system.clone(), built, own)),
            boots: boots.and_then(|declared| declared.boots.clone()),
            apps: readable.then(|| apps.collect()),
            files: files::wanted(declared, controller, host, buckets).await?,
        })
    }
}

/// Returns the files and the apps of the host on which `controller` runs, and each thing of `own`.
pub async fn find<S>(
    controller: &Name,
    wanted: &Wanted,
    own: impl IntoIterator<Item = (&'static str, S)>,
) -> Result<Things<State<S>>> {
    let own = own.into_iter();
    let own = own.map(|(name, state)| (name.to_owned(), State::Own(state)));
    let apps = store::links(controller).await?.into_iter();
    let apps = apps.filter(|(name, _)| name.starts_with(APP));
    let apps = apps.map(|(name, path)| (name, State::App(Kept { path })));
    let files = files::find(&wanted.files).await?.into_iter();
    let files = files.map(|(name, placed)| (name, State::File(placed)));
    let things = own.chain(apps).chain(files);
    Ok(things
        .map(|(name, state)| (name, Found::ours(state)))
        .collect())
}

/// Returns the changes to the files of a host.
pub fn files<S, A>(wanted: &Wanted, found: &Things<State<S>>) -> Vec<Change<Step<A>>> {
    files::plan(&wanted.files, found)
}

/// Returns the changes to the apps of a host.
pub fn apps<S, A>(wanted: &Wanted, found: &Things<State<S>>) -> Vec<Change<Step<A>>> {
    let Some(apps) = &wanted.apps else {
        return Vec::new();
    };
    let kept = |name: &str, path: &StorePath| {
        let state = found.get(name).map(|found| &found.state);
        matches!(state, Some(State::App(kept)) if kept.path == *path)
    };
    let lacking = apps.iter().filter_map(|(name, need)| {
        let path = &need.system.path;
        let steps = vec![
            Step::Fetch(need.clone()),
            Step::Keep(name.clone(), path.clone()),
        ];
        let change = Change::to(name, &Kept { path: path.clone() }, steps);
        (!kept(name, path)).then_some(change)
    });
    let gone = found
        .keys()
        .filter(|name| name.starts_with(APP) && !apps.contains_key(*name));
    let gone = gone.map(|name| Change::delete(name, vec![Step::Drop(name.clone())]));
    lacking.chain(gone).collect()
}

/// Makes `step` on the host on which `controller` runs, or returns the platform's own step.
pub async fn make<'a, A>(controller: &Name, step: &'a Step<A>) -> Result<Option<&'a A>> {
    match step {
        Step::Own(own) => return Ok(Some(own)),
        Step::Fetch(need) => fetch(need).await?,
        Step::Keep(name, path) => store::link(controller, name, path).await?,
        Step::Drop(name) => store::unlink(controller, name).await?,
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
pub fn unless_refused<A>(change: Change<Step<A>>, need: &Need, found: &Systems) -> Change<Step<A>> {
    match &found.refused {
        Some(Refusal {
            serial,
            system,
            why,
        }) if (*serial, system) == (need.serial, &need.system.path) => change.refused(why),
        _ => change,
    }
}

/// Returns the systems of the host.
pub async fn systems() -> Result<Systems> {
    let read = Command::new(READLINK, ["-f", CURRENT, PROFILE]);
    let printed = Process::output(read).await?;
    let (tries, refused) = match trial().await? {
        Some(Trial { system, ended, .. }) if ended.is_none() => (Some(system), None),
        Some(Trial {
            serial,
            system,
            ended: Some(why),
        }) => (
            None,
            Some(Refusal {
                serial,
                system,
                why,
            }),
        ),
        _ => (None, None),
    };
    match store::paths(&printed)?.as_slice() {
        [runs, boots] => Ok(Systems {
            runs: runs.clone(),
            boots: boots.clone(),
            tries,
            refused,
        }),
        _ => Err(Error::Invalid {
            what: "links",
            value: String::from_utf8_lossy(&printed).into_owned(),
        }),
    }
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use locket::schema::declaration::{Declaration, Envelope};
    use locket::schema::test::{CLOUD, LOCKET, path, root};

    use super::*;

    /// Returns each app of which something is planned, and whether it is dropped, on a host with an
    /// old build of `site` and one of an app that is gone, where the newest declaration is `serial`.
    fn planned(serial: u64) -> Vec<(String, bool)> {
        let newest = Declaration {
            serial,
            ..Declaration::default()
        };
        let declared = Declared {
            envelope: Envelope::seal(&newest, &root(0).child(&LOCKET)).envelope,
            declaration: Arc::new(Declaration::default()),
        };
        let (controller, host) = (Name::from_static("no-controller"), CLOUD);
        let buckets = Buckets::default();
        let wanted = Wanted::of(&declared, &controller, &host, &buckets);
        let wanted = futures::executor::block_on(wanted).expect("no file is opened");
        let old = |name: &str| {
            let state = State::App(Kept { path: path("old") });
            (name.to_owned(), Found::ours(state))
        };
        let found: Things<State<()>> = ["app site", "app gone"].map(old).into();
        let changes = apps::<(), ()>(&wanted, &found).into_iter();
        changes
            .map(|change| (change.thing, change.to.is_none()))
            .collect()
    }

    #[test]
    fn a_host_keeps_its_newest_apps_alone_and_all_of_them_where_it_cannot_read_the_newest() {
        let (site, gone) = ("app site".to_owned(), "app gone".to_owned());
        assert_eq!(planned(1), [(site, false), (gone, true)]);
        assert_eq!(planned(2), []);
    }
}
