//! `nix-darwin`: switches a Mac to its declared system, as `darwin-rebuild switch` does, and places
//! its files, a guest's credential among them, and its apps. Beside that it keeps the Mac's tokens
//! fresh, and publishes its backups.

mod backup;
mod switch;

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::pin::pin;
use std::time::Duration;

use controller::{Change, Controller, Permit, Resources};
use futures::future::select;
use host::storage::refreshing;
use host::{Error, Need, Result};
use host::{State, Step, Unit, Wanted};
use locket::schema::nix::{NIX_DARWIN, SYSTEM, Systems};
use locket::schema::setting::HOST;
use locket::schema::{Name, Report, Transient as _};
use locket::{Command, Declared, Process, setting, sleep};

use crate::switch::{Act, LABEL};

const LAUNCHCTL: &str = "launchctl";

const ACTIVATION: &str = "activate.log";

const POLL: Duration = Duration::from_secs(5);

controller::export!(Darwin::here()?);

struct Darwin {
    host: Name,
}

impl Darwin {
    fn here() -> locket::Result<Darwin> {
        Ok(Darwin {
            host: setting(HOST)?,
        })
    }
}

impl Controller for Darwin {
    const NAME: Name = NIX_DARWIN;

    // The database may run on a guest of this Mac, or be what a switch repairs.
    const WAITS: bool = false;
    const OUTSIDE: bool = false;

    type Wanted = Wanted;
    type State = State<Systems>;
    type Step = Step<Act>;

    async fn wanted(
        &self,
        declared: &Declared,
    ) -> locket::schema::Result<BTreeMap<String, Wanted>> {
        let wanted = Wanted::of(declared, &NIX_DARWIN, &self.host).await?;
        Ok([(self.host.to_string(), wanted)].into())
    }

    async fn find(
        &self,
        _: &str,
        wanted: &Wanted,
        _: &BTreeSet<String>,
    ) -> locket::schema::Result<Resources<State<Systems>>> {
        job().await?;
        let own = [(SYSTEM, host::systems().await?)];
        Ok(host::find(&NIX_DARWIN, wanted, own).await?)
    }

    async fn beside(&self) -> Infallible {
        let tokens = pin!(refreshing(&self.host));
        select(tokens, pin!(backup::publishing(&self.host)))
            .await
            .factor_first()
            .0
    }

    /// Returns the switch last, so that a system starts with its files and apps.
    fn plan(wanted: &Wanted, found: &Resources<State<Systems>>) -> Vec<Change<Step<Act>>> {
        let mut changes = host::files(wanted, found);
        changes.extend(host::apps(wanted, found));
        let system = found.get(SYSTEM).map(|found| &found.state);
        let (Some(need), Some(State::Own(systems))) = (&wanted.system, system) else {
            return changes;
        };
        if let Some(act) = switch::next(need, systems) {
            let begins = matches!(act, Act::Activate(_));
            let fetch = begins.then(|| Step::Fetch(need.clone()));
            let steps = fetch.into_iter().chain([Step::Own(act)]).collect();
            let change = Change::to(SYSTEM, &Systems::of(&need.system.path), steps);
            changes.push(if begins {
                host::unless_refused(change, need, systems)
            } else {
                change
            });
        }
        changes
    }

    async fn make(&self, _: &str, step: &Step<Act>, _: &Permit) -> locket::schema::Result<()> {
        match host::make(&NIX_DARWIN, step).await? {
            None => {}
            Some(Act::Activate(need)) => activate(need).await?,
            Some(Act::End) => host::end().await?,
            Some(Act::Fail(runs)) => {
                let why = job().await?;
                let why = why.map_or_else(|| Error::Runs(runs.clone()), Error::Activation);
                return Err(give_up(&why).await.into());
            }
        }
        Ok(())
    }
}

/// Activates the system that `need` names, and waits until the activation has ended.
async fn activate(need: &Need) -> Result<()> {
    let target = &need.system.path;
    host::begin(need).await?;
    let activated = async {
        Process::output(host::set_profile(target)).await?;
        Process::output(kickstart()).await?;
        if let Some(why) = job().await? {
            return Err(Error::Activation(why));
        }
        let runs = host::systems().await?.runs;
        if runs == *target {
            Ok(())
        } else {
            Err(Error::Runs(runs))
        }
    };
    match activated.await {
        Ok(()) => host::end().await,
        Err(error) if error.is_transient() => Err(error),
        Err(error) => Err(give_up(&error).await),
    }
}

async fn give_up(why: &Error) -> Error {
    host::give_up(Report::new(why).to_string()).await
}

fn service() -> String {
    format!("system/{LABEL}")
}

fn kickstart() -> Command {
    Command::new(LAUNCHCTL, ["kickstart".to_owned(), service()])
}

/// Waits until the activation's job is not running, and returns why its last run failed, if it did.
async fn job() -> Result<Option<String>> {
    loop {
        let print = Command::new(LAUNCHCTL, ["print".to_owned(), service()]);
        let printed = Process::output(print).await?;
        match switch::job(&String::from_utf8_lossy(&printed)) {
            Unit::Active => sleep(POLL).await,
            ended => return ended.failure(ACTIVATION).await,
        }
    }
}
