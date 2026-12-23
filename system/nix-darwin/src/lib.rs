//! `nix-darwin`: switches a Mac to the system that the declaration configures, as `darwin-rebuild
//! switch` does, with no rollback, and places the Mac's files, a guest's credential among them, and
//! its apps.
//!
//! It is a [`Controller`] with one place, its own host, and the things that it shares with `nixos`
//! ([`system::host`]). It plans how the Mac switches from what the Mac runs (`switch`). Beside the
//! controller, it keeps the Mac's tokens fresh ([`refreshing`]).

mod switch;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::pin::pin;
use std::time::Duration;

use bindings::exports::locket::controller::look;
use bindings::exports::wasi::cli::run;
use controller::{Change, Controller, Permit, Things};
use futures::future::{Either, select};
use locket::schema::database::Position;
use locket::schema::nix::{NIX_DARWIN, SYSTEM, Systems};
use locket::schema::setting::HOST;
use locket::schema::{Name, Report, Transient as _};
use locket::{Command, Declared, Process, setting, sleep};
use system::buckets::{Buckets, refreshing};
use system::host::{self, State, Step, Unit, Wanted};
use system::{Error, Need, Result};

use crate::switch::{Act, LABEL};

/// The launchd control program.
const LAUNCHCTL: &str = "launchctl";

/// The file in [`LOGS`](system::log::LOGS) to which the activation's job writes its standard
/// output and error.
const ACTIVATION: &str = "activate.log";

/// The wait between two looks at the job while it is changing the Mac.
const POLL: Duration = Duration::from_secs(5);

/// The component: it exports `wasi:cli/run`.
struct Component;

impl run::Guest for Component {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = running().await;
        eprintln!("nix-darwin stopped: {}", Report::new(&error));
        Err(())
    }
}

impl look::Guest for Component {
    async fn look(declaration: Vec<u8>) -> locket::schema::Result<Vec<Vec<u8>>> {
        controller::look(Darwin::here(&Buckets::default())?, declaration).await
    }
}

/// Runs the controller, with what runs beside it.
async fn running() -> locket::Result<Infallible> {
    let buckets = Buckets::default();
    let making = pin!(controller::run(Darwin::here(&buckets)?));
    match select(making, pin!(refreshing(&buckets))).await {
        Either::Left((stopped, _)) => stopped,
        Either::Right((never, _)) => match never {},
    }
}

/// The controller of a Mac.
struct Darwin<'a> {
    /// The Mac.
    host: Name,
    /// The Mac's buckets.
    buckets: &'a Buckets,
}

impl<'a> Darwin<'a> {
    /// Returns the controller of the Mac that the component runs on, whose buckets are `buckets`.
    ///
    /// # Errors
    ///
    /// Returns the error of a setting that is not there.
    fn here(buckets: &'a Buckets) -> locket::Result<Darwin<'a>> {
        let host = setting(HOST)?;
        Ok(Darwin { host, buckets })
    }
}

impl Controller for Darwin<'_> {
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
        let wanted = Wanted::of(declared, &NIX_DARWIN, &self.host, self.buckets).await?;
        Ok([(self.host.to_string(), wanted)].into())
    }

    async fn find(
        &self,
        _: &str,
        wanted: &Wanted,
    ) -> locket::schema::Result<Things<State<Systems>>> {
        job().await?;
        let own = [(SYSTEM, host::systems().await?)];
        Ok(host::find(&NIX_DARWIN, wanted, own).await?)
    }

    async fn changed(&self) -> Position {
        self.buckets.changed().await
    }

    /// Returns the files, the apps, and then the switch, so that a system starts with what it needs.
    fn plan(wanted: &Wanted, found: &Things<State<Systems>>) -> Vec<Change<Step<Act>>> {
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

/// Sets the profile to the system that `need` names, starts the activation's job, and waits until the
/// job has ended.
///
/// # Errors
///
/// Returns [`Error::GivenUp`] with the job's last lines if the job failed, or with the system that the
/// Mac runs after it if that is another, and the errors of the programs that may pass.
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

/// Ends the trial of a system that the Mac gives up for `why`, and returns the error that says so.
async fn give_up(why: &Error) -> Error {
    host::give_up(Report::new(why).to_string()).await
}

/// Returns the service target of the activation's job in launchd's system domain.
fn service() -> String {
    format!("system/{LABEL}")
}

/// Returns the command that starts the activation's job if it is not running.
fn kickstart() -> Command {
    Command::new(LAUNCHCTL, ["kickstart".to_owned(), service()])
}

/// Waits until the activation's job is not running, and returns why its last run failed, if it did:
/// the last lines of its output, or its exit status where it wrote none.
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

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Component;

    wit_bindgen::generate!({
        path: ["../../core/locket/wit", "world.wit"],
        world: "locket:nix-darwin-component/nix-darwin",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:builder/store@3.0.0": ::system::builder::store,
            "locket:database/types@3.0.0": ::locket::database::types,
            "locket:database/read@3.0.0": ::locket::database::read,
            "locket:database/write@3.0.0": ::locket::database::write,
            "locket:kernel/host@3.0.0": ::locket::host,
            "locket:key/open@3.0.0": ::locket::key::open,
            "locket:key/token@3.0.0": ::locket::key::token,
            "locket:programs/unsafe@3.0.0": ::locket::programs,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
