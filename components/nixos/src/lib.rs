//! `nixos`: switches a NixOS host to the system the declaration states, with a trial that reverts
//! a switch not confirmed.
//!
//! Told each declaration of `locket:declaration@1`, it reads its host's newest switch on
//! `locket:switch@1` and observes the host: the systems its links name, its boot id, the trial's
//! units, and the layouts of the system it runs and of the one switched to. It takes the step
//! [`switch::next`] returns through `proc`, and observes again, until there is none. Each switch it
//! publishes is conditional on the one it read. A step that fails for good is the switch's
//! failure, published with what the program wrote last.
//!
//! Its setting [`PORT`] is the port of the host's cache, which it substitutes from.

pub mod command;
pub mod layout;
pub mod switch;

use std::time::Duration;

use bindings::exports::locket::keyvalue::watcher;
use bindings::wasi::config::store;
use locket::guest::keyvalue::store::Bucket;
use locket::nix::{Stage, StorePath};
use nix_store::cache::PORT;
use nix_store::file;
use nix_store::proc::output;
use nix_store::reconcile::{report, retry, sleep};
use nix_store::system::{self, Links, PROFILE, Switches};
use nix_store::{Cache, Error, Result};

use crate::layout::Layout;
use crate::switch::{ACTIVATION, Observed, REVERT, SWITCH, Shown, Step, TIMER, TRIAL, Unit};

/// The directory of the store, which the component's grant reads.
const STORE: &str = "/nix/store";

/// The directory of Linux's random numbers, which the component's grant reads.
const RANDOM: &str = "/proc/sys/kernel/random";

/// The file of [`RANDOM`] that holds the boot's id.
const BOOT_ID: &str = "boot_id";

/// The wait before a round observes again a host a unit is changing.
const POLL: Duration = Duration::from_secs(5);

/// The component: it exports `locket:keyvalue/watcher`.
struct Nixos;

impl watcher::Guest for Nixos {
    async fn on_set(_: Bucket, _: String, value: Vec<u8>) {
        if let Err(error) = retry("switching the host", async || told(&value).await).await {
            eprintln!("host not switched: {}", report(&error));
        }
    }

    async fn on_delete(_: Bucket, _: String) {}
}

/// Switches the host toward the system the declaration `value` encodes states, until it has no
/// step to take.
async fn told(value: &[u8]) -> Result<()> {
    let host = setting(locket::setting::HOST)?;
    let cache: Cache = setting(PORT)?.parse()?;
    let declared = system::declared(value, &host)?;
    let mut substituted = None;
    loop {
        let switches = Switches::read(&host).await?;
        let Some(target) = system::target(declared.as_ref(), switches.last()).cloned() else {
            return Ok(());
        };
        let stage = system::stage(&target, switches.last()).cloned();
        let observed = observe(&target, substituted.as_ref() == Some(&target)).await?;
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
            Step::Commit { previous } => {
                let outcome = undone(commit(&target).await, &previous, true).await?;
                switches.publish(&target, Stage::Done(outcome)).await?;
                continue;
            }
            Step::Boot { previous } => {
                let outcome = undone(boot(&target).await, &previous, false).await?;
                if outcome.is_ok() {
                    return std::future::pending().await;
                }
                switches.publish(&target, Stage::Done(outcome)).await?;
                continue;
            }
            Step::Substitute => output(system::substitute(cache, &target)).await.map(|_| {
                substituted = Some(target.clone());
            }),
            Step::Reset(units) => ran(command::reset(&units)).await,
            Step::Try => ran(command::trial()).await,
            Step::Activate => ran(command::activate(SWITCH, &target.0)).await,
            Step::Revert => revert().await,
            Step::Stop => ran(command::stop()).await,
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

/// Runs `command` to its exit.
async fn ran(command: locket::guest::proc::proc::Command) -> Result<()> {
    output(command).await.map(drop)
}

/// Reverts now: starts the trial's service, then stops its timer.
async fn revert() -> Result<()> {
    for command in command::revert() {
        ran(command).await?;
    }
    Ok(())
}

/// Sets the profile to `target` and installs its boot entry.
async fn commit(target: &StorePath) -> Result<()> {
    ran(system::set_profile(target)).await?;
    ran(command::boot(target)).await
}

/// Sets the profile to `target`, installs its boot entry, and reboots the host.
async fn boot(target: &StorePath) -> Result<()> {
    commit(target).await?;
    ran(command::reboot()).await
}

/// Returns the outcome of a commit or a boot that ended `ended`. Where it failed for good, sets
/// the profile back to `previous`, installs its boot entry, and where `activate`, activates it;
/// the outcome is then why it failed, and why that failed where it did.
///
/// # Errors
///
/// Returns the failure of `ended` that may pass.
async fn undone(
    ended: Result<()>,
    previous: &StorePath,
    activate: bool,
) -> Result<Result<(), String>> {
    let error = match ended {
        Ok(()) => return Ok(Ok(())),
        Err(error) if error.is_transient() => return Err(error),
        Err(error) => error,
    };
    let restored = async {
        commit(previous).await?;
        if activate {
            ran(command::activate(TRIAL, PROFILE)).await?;
        }
        Ok::<_, Error>(())
    };
    Ok(Err(match restored.await {
        Ok(()) => error.reason(),
        Err(unrestored) => format!("{}\nnot restored: {}", error.reason(), unrestored.reason()),
    }))
}

/// Observes the host: the systems its links name, the trial's units, and whether `target`
/// reboots; `substituted` is whether this round substituted `target`.
async fn observe(target: &StorePath, substituted: bool) -> Result<Observed> {
    let Links { current, profile } = Links::read().await?;
    let shown = output(command::show()).await?;
    let mut units = switch::units(&String::from_utf8_lossy(&shown));
    let mut unit = |name: &str| units.remove(name).unwrap_or_default();
    let (timer, revert, activation) = (unit(TIMER).unit, unit(REVERT).unit, unit(ACTIVATION));
    Ok(Observed {
        current,
        profile,
        boot_id: boot_id().await?,
        substituted,
        reboots: reboots(target).await?,
        timer,
        revert,
        activation: failure(activation).await?,
    })
}

/// Returns the unit `shown`, failed with the last lines its invocation wrote where it wrote any.
async fn failure(shown: Shown) -> Result<Unit> {
    match shown {
        Shown {
            unit: Unit::Failed(result),
            invocation: Some(invocation),
        } => {
            let lines = output(command::journal(&invocation)).await?;
            let lines = String::from_utf8_lossy(&lines).trim().to_owned();
            Ok(Unit::Failed(if lines.is_empty() { result } else { lines }))
        }
        Shown { unit, .. } => Ok(unit),
    }
}

/// Returns whether the host reaches `target` from the system it runs only by a reboot, as their
/// layouts state; a system the store lacks, or whose toplevel states no layout, states none.
async fn reboots(target: &StorePath) -> Result<bool> {
    let files = output(command::layouts(target)).await?;
    let files = String::from_utf8_lossy(&files);
    let mut layouts = Vec::new();
    for path in files.lines() {
        let relative = path
            .strip_prefix(STORE)
            .and_then(|path| path.strip_prefix('/'));
        let relative = relative.ok_or_else(|| Error::Invalid {
            what: "store path",
            value: path.to_owned(),
        })?;
        let layout = match file::read(STORE, relative).await? {
            Some(json) => Layout::parse(&json)?,
            None => Layout::default(),
        };
        layouts.push(layout);
    }
    match layouts.as_slice() {
        [running, to] => Ok(running.reboots(to)),
        _ => Err(Error::Invalid {
            what: "layouts",
            value: files.into_owned(),
        }),
    }
}

/// Returns the boot the host runs.
///
/// # Errors
///
/// Returns [`Error::Invalid`] where the kernel states none.
async fn boot_id() -> Result<String> {
    let read = file::read(RANDOM, BOOT_ID).await?;
    let read = read.map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned());
    read.filter(|boot_id| !boot_id.is_empty())
        .ok_or_else(|| Error::Invalid {
            what: "boot id",
            value: format!("{RANDOM}/{BOOT_ID}"),
        })
}

/// Returns the value of the setting `name`.
fn setting(name: &str) -> Result<String> {
    let value = store::get(name).map_err(|error| match error {
        store::Error::Upstream(message) | store::Error::Io(message) => {
            locket::Error::Retry(message)
        }
    })?;
    Ok(value.ok_or_else(|| locket::Error::Reject(format!("no setting `{name}`")))?)
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Nixos`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Nixos;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:nixos-component/nixos",
        with: {
            "locket:component/types@1.0.0": ::locket::guest::component::types,
            "locket:keyvalue/store@0.1.0": ::locket::guest::keyvalue::store,
            "locket:keyvalue/atomics@0.1.0": ::locket::guest::keyvalue::atomics,
            "locket:proc/proc@1.0.0": ::locket::guest::proc::proc,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": generate,
        },
    });

    export!(Nixos with_types_in self);
}
