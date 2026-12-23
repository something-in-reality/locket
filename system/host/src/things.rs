//! What `nixos` and `nix-darwin` make alike. Each is a [`Controller`](controller::Controller) with
//! one place, the host it runs on, and these things in it:
//!
//! - `file <path>`, each file of the host's secrets directory (`files`).
//! - `app <name>`, the build of each app that runs on the host, which a link keeps in its store.
//! - [`SYSTEM`], what the host runs, boots and tries ([`Systems`]). How a host switches is its
//!   platform's own, planned by the component.
//!
//! A switch is not one step: it can restart the component that makes it, or the host, and the
//! database may be away. So the host itself says what it tries: a switch that begins writes the file
//! `TRIAL` in the component's own directory, and removes it once the host has committed to the
//! system. A component that finds the file continues the switch from what the host then runs, or
//! gives it up, which the file then says, and why. A system that the host gave up is refused until a
//! newer declaration, whether or not the database ever took the event.
//!
//! Where the newest declaration has a format that this version does not read, only its envelope is
//! known, which names the host's system. The host then switches to that system, whose version reads
//! the rest, and keeps its apps as they are.
//!
//! [`SYSTEM`]: locket::schema::nix::SYSTEM

use std::collections::BTreeMap;

use controller::{Change, Found, Things};
use locket::filesystem::directory;
use locket::schema::Name;
use locket::schema::declaration::System;
use locket::schema::nix::{Kept, Refusal, StorePath, Systems};
use locket::{Command, Declared, Process};
use serde::{Deserialize, Serialize};
use wasip3::filesystem::types::ErrorCode;

use crate::buckets::Buckets;
use crate::error::failed;
use crate::files::{self, Content, Files, Placed};
use crate::store::{self, READLINK};
use crate::{APP, Error, Need, Result, app, derivation, fetch, system};

/// The component's own directory.
const STATE: &str = "/state";

/// The file that says which system the host tries, or gave up, in [`STATE`].
const TRIAL: &str = "trial";

/// The system profile, which names the system the host boots.
pub const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the host runs, written by activation.
pub const CURRENT: &str = "/run/current-system";

/// The program that sets a profile.
const NIX_ENV: &str = "nix-env";

/// What a declaration wants of a host.
#[derive(Debug, Default)]
pub struct Wanted {
    /// The host's system, or `None` if it runs its image.
    pub system: Option<Need>,
    /// Each app that runs on the host, by the name of its thing, or `None` where only the envelope
    /// of the newest declaration is read.
    apps: Option<BTreeMap<String, Need>>,
    /// The files of the host's secrets directory.
    files: Files,
}

/// What is found of a thing of a host, where `S` is what a platform finds of its own things.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum State<S> {
    /// The host's system, or another thing of its platform.
    Own(S),
    /// An app's build.
    App(Kept),
    /// A file.
    File(Placed),
}

/// A step that changes a host, where `A` is a step of its platform's own.
#[derive(Debug)]
pub enum Step<A> {
    /// A step of the platform's own.
    Own(A),
    /// Puts a build in the host's store.
    Fetch(Need),
    /// Keeps the build at the path, by the link of this name.
    Keep(String, StorePath),
    /// Removes the link of this name.
    Drop(String),
    /// Writes a file.
    Write(String, Content),
    /// Removes a file.
    Remove(String),
}

impl Wanted {
    /// Returns what `declared` wants of `host`, on which `controller` runs, with what is known of
    /// its `buckets`.
    ///
    /// # Errors
    ///
    /// Returns the kernel's error where it does not open the host's secrets now.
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
        Ok(Wanted {
            system: named.map(|system| need(system.clone(), built, own)),
            apps: (!declared.unread()).then(|| apps.collect()),
            files: files::wanted(declared, controller, host, buckets).await?,
        })
    }
}

/// Returns the files and the apps of the host on which `controller` runs, and each thing of `own`.
///
/// # Errors
///
/// Returns the errors of reading the files and the links.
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
///
/// # Errors
///
/// Returns the errors of [`fetch`], of the links and of the files.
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

/// What the file [`TRIAL`] says.
#[derive(Debug, Serialize, Deserialize)]
struct Trial {
    /// The serial of the declaration that names the system.
    serial: u64,
    /// The system.
    system: StorePath,
    /// Why the host gave it up, or `None` while it tries it.
    ended: Option<String>,
}

/// Returns what the file [`TRIAL`] says, or `None` where there is none or it does not parse.
async fn trial() -> Result<Option<Trial>> {
    let trial = locket::filesystem::read(STATE, TRIAL).await?;
    Ok(trial.and_then(|trial| serde_json::from_slice(&trial).ok()))
}

/// Writes the file [`TRIAL`].
async fn try_on(trial: &Trial) -> Result<()> {
    let trial = serde_json::to_vec(trial).expect("a trial serializes to JSON");
    Ok(locket::filesystem::write(STATE, TRIAL, &trial).await?)
}

/// Records that the host tries the system that `need` names, before anything of it changes.
///
/// # Errors
///
/// Returns the error of writing the file.
pub async fn begin(need: &Need) -> Result<()> {
    let trial = Trial {
        serial: need.serial,
        system: need.system.path.clone(),
        ended: None,
    };
    try_on(&trial).await
}

/// Records that the host no longer tries a system: it has committed to it, or runs another that was
/// declared since.
///
/// # Errors
///
/// Returns the error of removing the file.
pub async fn end() -> Result<()> {
    let directory = directory(STATE).await?;
    match directory.unlink_file_at(TRIAL.to_owned()).await {
        Ok(()) | Err(ErrorCode::NoEntry) => Ok(()),
        Err(code) => Err(failed("remove", format!("{STATE}/{TRIAL}"), code)),
    }
}

/// Records that the host gave up the system that it tries, for the reason `why`. Returns the error
/// that ends the trial: [`Error::GivenUp`], or the error of the file.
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

/// Returns `change`, the change of the host's system to the one that `need` names, refused if the
/// host gave that system up for the same declaration, as `found` says.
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
///
/// # Errors
///
/// Returns the error of reading the links or the file, and [`Error::Invalid`] if a link leads
/// elsewhere than to a system.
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
    /// Returns why the unit failed, if it did: the last lines of its file `log` in
    /// [`LOGS`](crate::log::LOGS), or the service manager's result where it wrote none.
    ///
    /// # Errors
    ///
    /// As [`log::last`](crate::log::last).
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

    use locket::schema::declaration::{Declaration, Envelope, FORMAT};
    use locket::schema::test::{CLOUD, GUEST, LOCKET, declaration, path, root};

    use super::*;

    /// Returns the needs of `host` under `declared`, without its files.
    fn wanted(declared: &Declared, host: &Name) -> Wanted {
        let controller = Name::from_static("no-controller");
        let buckets = Buckets::default();
        let wanted = Wanted::of(declared, &controller, host, &buckets);
        futures::executor::block_on(wanted).expect("no file is opened")
    }

    /// Returns `declaration` as the host's kernel stores it, whose newest envelope has `serial` and
    /// `format`.
    fn declared(declaration: Declaration, serial: u64, format: u32) -> Declared {
        let newer = Declaration {
            serial,
            ..declaration.clone()
        };
        let mut envelope = Envelope::seal(&newer, &root(0).child(&LOCKET)).envelope;
        envelope.format = format;
        Declared {
            envelope,
            declaration: Arc::new(declaration),
        }
    }

    /// Returns the apps `paths` as they are found, each by its name.
    fn found(apps: &[(&str, &str)]) -> Things<State<()>> {
        let apps = apps.iter().map(|&(name, at)| {
            let state = State::App(Kept { path: path(at) });
            (format!("{APP}{name}"), Found::ours(state))
        });
        apps.collect()
    }

    /// Returns the name of each thing that is planned, and whether it is deleted.
    fn planned(wanted: &Wanted, found: &Things<State<()>>) -> Vec<(String, bool)> {
        let changes = apps::<(), ()>(wanted, found);
        let shown = changes
            .into_iter()
            .map(|change| (change.thing, change.to.is_none()));
        shown.collect()
    }

    #[test]
    fn a_host_keeps_the_apps_that_run_on_it_alone() {
        let wanted = wanted(&declared(declaration(), 1, FORMAT), &CLOUD);
        let site = ("app site".to_owned(), false);
        assert_eq!(planned(&wanted, &found(&[])), std::slice::from_ref(&site));
        assert_eq!(planned(&wanted, &found(&[("site", "site")])), []);
        let old = found(&[("site", "site-old"), ("gone", "gone")]);
        let gone = ("app gone".to_owned(), true);
        assert_eq!(planned(&wanted, &old), [site, gone]);
    }

    #[test]
    fn a_system_that_the_host_gave_up_is_refused_until_another_declaration() {
        let wanted = wanted(&declared(declaration(), 1, FORMAT), &GUEST);
        let need = wanted.system.as_ref().expect("the guest's system");
        let after = |serial, system: &StorePath| {
            let found = Systems {
                runs: path("old"),
                boots: path("old"),
                tries: None,
                refused: Some(Refusal {
                    serial,
                    system: system.clone(),
                    why: "it failed".to_owned(),
                }),
            };
            let change = Change::<Step<()>>::to("system", &(), Vec::new());
            unless_refused(change, need, &found).steps.err()
        };
        let system = &need.system.path;
        assert_eq!(after(need.serial, system).as_deref(), Some("it failed"));
        assert_eq!(after(need.serial - 1, system), None);
        assert_eq!(after(need.serial, &path("other")), None);
    }

    #[test]
    fn a_host_follows_an_unread_envelope_to_its_system_and_keeps_its_apps() {
        let unread = declared(declaration(), 2, FORMAT + 1);
        let wanted = wanted(&unread, &GUEST);
        let need = wanted.system.as_ref().expect("the guest's system");
        assert_eq!(need.system, unread.envelope.systems[&GUEST]);
        assert_eq!(need.serial, 2);
        assert_eq!(planned(&wanted, &found(&[("gone", "gone")])), []);
    }
}
