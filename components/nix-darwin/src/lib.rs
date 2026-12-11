//! `nix-darwin`: switches a Mac to the declaration, as `darwin-rebuild switch` does, with no
//! rollback.
//!
//! Its `wasi:cli/run` subscribes to `locket:declaration@3` ([`nix_store::reconcile`]), and for
//! each declaration that becomes the newest switches the Mac as [`system::switch`] does, on the
//! platform [`Darwin`]. It observes the system the Mac runs and the activation's launchd job,
//! takes the step [`switch::next`] returns through `proc`, and observes again, until there is
//! none. It first fetches what the declaration places on the Mac: its system and each app, from
//! nix's substituters and then the builder. The activation runs as the launchd job [`LABEL`],
//! which the host's module loads, so it outlives a reload of the kernel's own job; `launchctl
//! kickstart` starts it and `launchctl print` observes it, and a failed run's reason is the last
//! lines of the output the job writes. A step that fails for good is the switch's failure,
//! published with what the program wrote last. A fetch that may pass is taken again after a
//! backoff, the switch still `Fetching`; a builder's refusal ends it.

mod switch;

use std::sync::Arc;

use bindings::exports::wasi::cli::run;
use locket::Process;
use locket::proc::proc::Command;
use locket::schema::Report;
use locket::schema::declaration::Declaration;
use locket::schema::nix::{Stage, StorePath};
use nix_store::Result;
use nix_store::log::LINES;
use nix_store::system::{self, Acted, Links, Platform, Step, taken};

use crate::switch::{Act, Job, LABEL, Observed};

/// launchd's manager.
pub(crate) const LAUNCHCTL: &str = "launchctl";

/// The directory the activation's job writes its output to, which the component's grant reads.
pub(crate) const OUTPUT: &str = "/var/log/locket";

/// The file of [`OUTPUT`] the activation's job writes its standard output and error to.
pub(crate) const ACTIVATION: &str = "activate.log";

/// The component: it exports `wasi:cli/run`.
struct Component;

impl run::Guest for Component {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = nix_store::reconcile("switching the host", round).await;
        eprintln!("nix-darwin stopped: {}", Report::new(&error));
        Err(())
    }
}

/// Switches the Mac toward the system `declaration` states, until it has no step to take.
async fn round(declaration: Arc<Declaration>) -> Result<()> {
    system::switch(Darwin::default(), &declaration).await
}

/// macOS under nix-darwin, as a round switches a Mac: the serial of the switch whose activation
/// the round started.
#[derive(Debug, Default)]
struct Darwin {
    /// The serial of the switch whose activation the round started; `None` where it started none.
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

/// Returns the command that starts the activation's job, where it does not run.
pub(crate) fn kickstart() -> Command {
    Command::new(LAUNCHCTL, ["kickstart".to_owned(), service()])
}

/// Returns the command that describes the activation's job.
pub(crate) fn print() -> Command {
    Command::new(LAUNCHCTL, ["print".to_owned(), service()])
}

/// Sets the profile to `target`, and starts the activation's job.
async fn activate(target: &StorePath) -> Result<()> {
    Process::start(system::set_profile(target))
        .await?
        .output()
        .await?;
    Process::start(kickstart()).await?.output().await?;
    Ok(())
}

/// Observes the activation's job, failed with the last lines of its output where it wrote any.
async fn job() -> Result<Job> {
    let printed = Process::start(print()).await?.output().await?;
    let status = match switch::job(&String::from_utf8_lossy(&printed)) {
        Job::Failed(status) => status,
        job => return Ok(job),
    };
    let written = locket::filesystem::read(OUTPUT, ACTIVATION)
        .await?
        .unwrap_or_default();
    let written = String::from_utf8_lossy(&written);
    let lines: Vec<&str> = written
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let last = lines[lines.len().saturating_sub(LINES)..].join("\n");
    Ok(Job::Failed(if last.is_empty() { status } else { last }))
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Component;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:nix-darwin-component/nix-darwin",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:log/log@1.0.0": ::locket::log::log,
            "locket:proc/proc@1.0.0": ::locket::proc::proc,
            "locket:nix/store@2.0.0": ::nix_store::store::nix::store,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
