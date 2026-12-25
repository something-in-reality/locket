//! The host's files and its system, which `nixos` and `nix-darwin` find and plan alike.

use controller::{Change, Found, Resources};
use locket::controller::{FILE, Part, Target};
use locket::schema::Name;
use locket::schema::nix::{Boots, SYSTEM, StorePath, Systems};
use locket::{Command, Process};
use serde::Serialize;

use crate::files::{self, Content, Files, Placed};
use crate::store::{self, READLINK};
use crate::{Error, Need, Result, fetch};

pub(crate) const STATE: &str = "/state";

/// The system profile, which names the system the host boots.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// The link to the system the host runs, which an activation writes.
pub const CURRENT: &str = "/run/current-system";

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
    /// Returns what `part`, that of the component which switches `host`, wants of it.
    pub async fn of(part: &Part, host: &Name) -> Result<Wanted> {
        let resources = part.resources()?.remove(host.as_str());
        let mut resources = resources.unwrap_or_default();
        let target = resources.remove(SYSTEM).map(serde_json::from_value);
        let target: Option<Target> = target.transpose().map_err(|error| {
            let why = format!("the settings of `{SYSTEM}` do not decode: {error}");
            locket::schema::Error::Reject(why)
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

/// Returns the change by which a host with the systems `found` switches to the one that `need` names, found as `to`,
/// by `steps`, or `None` if it runs and boots that, and tries nothing. It is refused if the host gave the system up
/// for the same declaration.
pub fn switch<S, A>(
    need: &Need,
    found: &Systems,
    to: State<S>,
    steps: impl IntoIterator<Item = Step<A>>,
) -> Option<Change<State<S>, Step<A>>> {
    let target = &need.system.path;
    if *found == Systems::of(target) {
        return None;
    }
    let begins = found.begins(target);
    let fetch = begins.then(|| Step::Fetch(need.clone()));
    let steps = fetch.into_iter().chain(steps).collect();
    let change = Change::to(SYSTEM, to, steps);
    let refused = found.refused.as_ref().filter(|_| begins);
    let refused = refused.filter(|it| (it.serial, &it.system) == (need.serial, target));
    Some(match refused {
        Some(refusal) => change.refused(&refusal.why),
        None => change,
    })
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
