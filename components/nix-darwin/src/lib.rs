//! `nix-darwin`: switches a Mac to the system the declaration states, as `darwin-rebuild switch`
//! does, with no trial.
//!
//! Told each declaration of `locket:declaration@1`, it reads its host's newest switch on
//! `locket:switch@1`, the system the Mac runs and the activation's launchd job, takes the step
//! [`switch::next`] returns through `proc`, and observes again, until there is none. The
//! activation runs as the launchd job [`LABEL`], which the host's module loads, so it outlives a
//! reload of the kernel's own job; `launchctl kickstart` starts it and `launchctl print` observes
//! it, and a failed run's reason is the last lines of the output the job writes. Each switch it
//! publishes is conditional on the one it read. A step that fails for good is the switch's
//! failure, published with what the program wrote last. A substitution never fails for good: one
//! that fails is taken again after a backoff, the switch still `Substituting`.
//!
//! Its setting [`PORT`] is the port of the host's cache, which it substitutes from.

pub mod switch;

use std::time::Duration;

use bindings::exports::locket::keyvalue::watcher;
use locket::keyvalue::store::Bucket;
use locket::proc::proc::Command;
use locket::schema::nix::{Stage, StorePath};
use locket::schema::{Name, Report};
use locket::{open, setting};
use nix_store::cache::PORT;
use nix_store::file;
use nix_store::log::LINES;
use nix_store::proc::{command, output};
use nix_store::reconcile::{retry, sleep};
use nix_store::system::{self, Links, Switches};
use nix_store::{Cache, Result};

use crate::switch::{Job, LABEL, Observed, Step};

/// launchd's manager.
pub const LAUNCHCTL: &str = "launchctl";

/// The directory the activation's job writes its output to, which the component's grant reads.
pub const OUTPUT: &str = "/var/log/locket";

/// The file of [`OUTPUT`] the activation's job writes its standard output and error to.
pub const ACTIVATION: &str = "activate.log";

/// The wait before a round observes again an activation that runs.
const POLL: Duration = Duration::from_secs(5);

/// The component: it exports `locket:keyvalue/watcher`.
struct NixDarwin;

impl watcher::Guest for NixDarwin {
    async fn on_set(_: Bucket, _: String, value: Vec<u8>) {
        if let Err(error) = retry("switching the host", async || told(&value).await).await {
            eprintln!("host not switched: {}", Report::new(&error));
        }
    }

    async fn on_delete(_: Bucket, _: String) {}
}

/// Switches the Mac toward the system the declaration `value` encodes states, where the
/// locket's key signed it, until it has no step to take.
async fn told(value: &[u8]) -> Result<()> {
    let host: Name = setting(locket::schema::setting::HOST)?;
    let cache: Cache = setting(PORT)?;
    let declaration = open(&locket::schema::decode(value)?)?;
    let declared = system::declared(&declaration, &host);
    let (mut substituted, mut activated) = (None, None);
    loop {
        let switches = Switches::read(&host).await?;
        let Some(target) = system::target(declared.as_ref(), switches.last()).cloned() else {
            return Ok(());
        };
        let stage = system::stage(&target, switches.last()).cloned();
        let observed = Observed {
            current: Links::read().await?.current,
            substituted: substituted.as_ref() == Some(&target),
            activated: activated.as_ref() == Some(&target),
            job: job().await?,
        };
        let acted = match switch::next(&target, stage.as_ref(), &observed) {
            Step::Wait => return Ok(()),
            Step::Poll => {
                sleep(POLL).await;
                continue;
            }
            Step::Publish(stage) => {
                switches.publish(&target, stage).await?;
                continue;
            }
            Step::Substitute => system::substitute(cache, &target).await.map(|()| {
                substituted = Some(target.clone());
            }),
            Step::Activate => activate(&target).await.map(|()| {
                activated = Some(target.clone());
            }),
        };
        if let Err(error) = acted {
            if error.is_transient() {
                return Err(error);
            }
            switches
                .publish(&target, Stage::Done(Err(error.reason())))
                .await?;
        }
    }
}

/// Returns the service target of the activation's job in launchd's system domain.
fn service() -> String {
    format!("system/{LABEL}")
}

/// Returns the command that starts the activation's job, where it does not run.
pub fn kickstart() -> Command {
    command(LAUNCHCTL, ["kickstart".to_owned(), service()])
}

/// Returns the command that describes the activation's job.
pub fn print() -> Command {
    command(LAUNCHCTL, ["print".to_owned(), service()])
}

/// Sets the profile to `target`, and starts the activation's job.
async fn activate(target: &StorePath) -> Result<()> {
    output(system::set_profile(target)).await?;
    output(kickstart()).await.map(drop)
}

/// Observes the activation's job, failed with the last lines of its output where it wrote any.
async fn job() -> Result<Job> {
    let printed = output(print()).await?;
    let status = match switch::job(&String::from_utf8_lossy(&printed)) {
        Job::Failed(status) => status,
        job => return Ok(job),
    };
    let written = file::read(OUTPUT, ACTIVATION).await?.unwrap_or_default();
    let written = String::from_utf8_lossy(&written);
    let lines: Vec<&str> = written
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let last = lines[lines.len().saturating_sub(LINES)..].join("\n");
    Ok(Job::Failed(if last.is_empty() { status } else { last }))
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`NixDarwin`].
mod bindings {
    #![allow(unsafe_code)]

    use super::NixDarwin;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:nix-darwin-component/nix-darwin",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:keyvalue/store@0.1.0": ::locket::keyvalue::store,
            "locket:keyvalue/atomics@0.1.0": ::locket::keyvalue::atomics,
            "locket:proc/proc@1.0.0": ::locket::proc::proc,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(NixDarwin with_types_in self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_activation_s_job_is_started_by_kickstart_and_observed_by_print() {
        for (command, subcommand) in [(kickstart(), "kickstart"), (print(), "print")] {
            assert_eq!(command.program, LAUNCHCTL);
            assert_eq!(
                command.arguments,
                [subcommand, "system/org.nixos.locket-activate"]
            );
        }
    }
}
