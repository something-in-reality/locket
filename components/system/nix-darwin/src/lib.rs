//! `nix-darwin`: switches a Mac to the declaration, as `darwin-rebuild switch` does, with no
//! rollback.
//!
//! Its `wasi:cli/run` follows its kernel's declarations ([`system::reconcile`]). For each
//! declaration that becomes the newest, it switches the Mac with [`host::switch`] on the
//! platform `Darwin`. It observes the system the Mac is running and the activation's launchd
//! job, performs the step returned by `switch::next` through `proc`, and observes again, until
//! no step remains. It first fetches what the declaration installs on the Mac (its system and
//! each app) from nix's substituters, then from the builder. The activation runs as the launchd
//! job `LABEL`, which the host's module loads, so it survives a reload of the kernel's own job.
//! `launchctl kickstart` starts the job and `launchctl print` observes it; the reason for a failed
//! run is the last lines of the output the job writes. A step that fails permanently fails the
//! switch, which is published with the last output of the program. A fetch that fails transiently
//! is retried after a backoff, with the switch still `Fetching`; a rejection from the builder ends
//! the switch.
//!
//! Each round first places the Mac's sealed files, a guest's credential among them, and their
//! token files are kept fresh beside the rounds ([`system::secrets`]).

mod switch;

use std::sync::Arc;

use bindings::exports::wasi::cli::run;
use locket::Declared;
use locket::Process;
use locket::proc::Command;
use locket::schema::Report;
use locket::schema::nix::{Stage, StorePath};
use system::Result;
use system::host::{self, Acted, Links, Platform, Step, taken};

use crate::switch::{Act, Job, LABEL, Observed};

/// The launchd control program.
pub(crate) const LAUNCHCTL: &str = "launchctl";

/// The file in [`LOGS`](system::log::LOGS) to which the activation's job writes its standard
/// output and error.
pub(crate) const ACTIVATION: &str = "activate.log";

/// The component: it exports `wasi:cli/run`.
struct Component;

impl run::Guest for Component {
    async fn run() -> std::result::Result<(), ()> {
        let switching = system::reconcile("switching the host", round);
        let Err(error) = system::secrets::refreshing(switching).await;
        eprintln!("nix-darwin stopped: {}", Report::new(&error));
        Err(())
    }
}

/// Places the Mac's sealed files, then switches the Mac to the system configured in `declared`,
/// until no step remains.
async fn round(declared: Arc<Declared>) -> Result<()> {
    system::secrets::placed().await;
    host::switch(Darwin::default(), &declared).await
}

/// The nix-darwin platform used by a round to switch a Mac. It records the serial of the switch
/// whose activation the round started.
#[derive(Debug, Default)]
struct Darwin {
    /// The serial of the switch whose activation the round started, or `None` if it started none.
    activated: Option<u64>,
}

impl Platform for Darwin {
    type Observed = Observed;
    type Act = Act;

    async fn observe(
        &mut self,
        serial: u64,
        _: &StorePath,
        links: Links,
        fetched: bool,
    ) -> Result<Observed> {
        Ok(Observed {
            current: links.current,
            fetched,
            activated: self.activated == Some(serial),
            job: job().await?,
        })
    }

    fn next(system: &StorePath, stage: Option<&Stage>, observed: &Observed) -> Step<Act> {
        switch::next(system, stage, observed)
    }

    async fn act(&mut self, serial: u64, act: Act) -> Result<Acted> {
        match act {
            Act::Activate(system) => taken(activate(&system).await.map(|()| {
                self.activated = Some(serial);
            })),
        }
    }
}

/// Returns the service target of the activation's job in launchd's system domain.
fn service() -> String {
    format!("system/{LABEL}")
}

/// Returns the command that starts the activation's job if it is not running.
pub(crate) fn kickstart() -> Command {
    Command::new(LAUNCHCTL, ["kickstart".to_owned(), service()])
}

/// Returns the command that describes the activation's job.
pub(crate) fn print() -> Command {
    Command::new(LAUNCHCTL, ["print".to_owned(), service()])
}

/// Sets the profile to `target`, and starts the activation's job.
async fn activate(target: &StorePath) -> Result<()> {
    Process::start(host::set_profile(target))
        .await?
        .output()
        .await?;
    Process::start(kickstart()).await?.output().await?;
    Ok(())
}

/// Returns the state of the activation's job. A failed job carries the last lines of its output,
/// if it wrote any.
async fn job() -> Result<Job> {
    let printed = Process::start(print()).await?.output().await?;
    let status = match switch::job(&String::from_utf8_lossy(&printed)) {
        Job::Failed(status) => status,
        job => return Ok(job),
    };
    let last = system::log::last(ACTIVATION).await?;
    Ok(Job::Failed(if last.is_empty() { status } else { last }))
}

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Component;

    wit_bindgen::generate!({
        path: ["../../../crates/locket/wit", "world.wit"],
        world: "locket:nix-darwin-component/nix-darwin",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:database/database@2.0.0": ::locket::database,
            "locket:kernel/host@3.0.0": ::locket::host,
            "locket:kernel/identity@3.0.0": ::locket::identity,
            "locket:kernel/proc@3.0.0": ::locket::proc,
            "locket:nix/cache@4.0.0": ::system::store::nix::cache,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
