//! `nixos`: switches a NixOS host to the system the declaration states, with a rollback that
//! reverts a switch not confirmed, and confirms each counted boot of the host.
//!
//! Told each declaration of `locket:declaration@2`, it reads its host's newest switch on
//! `locket:switch@3` and what is due of it ([`system::target`]), and observes the host: the systems its links name, its boot id and the
//! assessment of its boot, the rollback's units and the one that confirms a counted boot, and the
//! layouts of the system it runs and of the one switched to. It takes the step
//! [`switch::next`] returns through `proc`, and observes again, until there is none. Each switch it
//! publishes is conditional on the one it read. A step that fails for good is the switch's
//! failure, published with what the program wrote last. A switch first fetches what the
//! declaration places on the host, from nix's substituters and then the builder: a fetch that may
//! pass is taken again after a backoff, the switch still `Fetching`, and a builder's refusal ends
//! it. A confirmation that fails ends the round and publishes nothing: the boot it would have
//! confirmed falls back.
//!
//! Its setting [`CONFIRM_TIMEOUT`] is the confirm timeout.

mod command;
mod layout;
mod switch;

use std::time::Duration;

use bindings::exports::locket::keyvalue::watcher;
use locket::keyvalue::store::Bucket;
use locket::schema::nix::{Stage, StorePath, SwitchError};
use locket::schema::{Name, Report};
use locket::{Process, open, retry, setting, sleep};
use nix_store::system::{self, Links, PROFILE, Switches};
use nix_store::{Error, Result};

use crate::command::Checks;
use crate::layout::Layout;
use crate::switch::{
    ACTIVATION, CONFIRM_TIMEOUT, CONFIRMED, ConfirmTimeout, Observed, REVERT, ROLLBACK, SWITCH,
    Shown, Step, TIMER, Unit,
};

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
        if let Err(error) = retry("switching the host", Error::is_transient, || told(&value)).await
        {
            eprintln!("host not switched: {}", Report::new(&error));
        }
    }

    async fn on_delete(_: Bucket, _: String) {}
}

/// Switches the host toward the system the declaration `value` encodes states, where the
/// locket's key signed it, until it has no step to take.
async fn told(value: &[u8]) -> Result<()> {
    let host: Name = setting(locket::schema::setting::HOST)?;
    let period: ConfirmTimeout = setting(CONFIRM_TIMEOUT)?;
    let declaration = open(&locket::schema::decode(value)?)?;
    let mut fetched = None;
    loop {
        let switches = Switches::read(&host).await?;
        let links = Links::read().await?;
        let Some(toward) = system::target(&declaration, &host, switches.last(), &links) else {
            return Ok(());
        };
        let stage = system::stage(&toward, switches.last(), &links).cloned();
        let Some(target) = toward.system.clone() else {
            if system::imaged(&declaration, &host, &toward, stage.as_ref(), switches).await? {
                continue;
            }
            return Ok(());
        };
        let observed = observe(&target, fetched == Some(toward.serial)).await?;
        let acted = match switch::next(&target, stage.as_ref(), &observed) {
            Step::Wait => return Ok(()),
            Step::Poll => {
                sleep(POLL).await;
                continue;
            }
            Step::Publish(stage) => {
                switches.publish(&toward, stage).await?;
                continue;
            }
            Step::Commit { previous } => {
                let outcome = undone(commit(&target, Checks::Run).await, &previous, true).await?;
                switches.publish(&toward, Stage::Done(outcome)).await?;
                continue;
            }
            Step::Boot { previous } => {
                let outcome = undone(boot(&target).await, &previous, false).await?;
                if outcome.is_ok() {
                    return std::future::pending().await;
                }
                switches.publish(&toward, Stage::Done(outcome)).await?;
                continue;
            }
            Step::Confirm => {
                ran(command::confirm()).await?;
                continue;
            }
            Step::Restore => commit(&observed.current, Checks::Skip).await,
            Step::Fetch => system::fetch(&declaration, &host).await.map(|()| {
                fetched = Some(toward.serial);
            }),
            Step::Reset(units) => ran(command::reset(&units)).await,
            Step::Try => ran(command::trial(period)).await,
            Step::Activate => ran(command::activate(SWITCH, &target.0, Checks::Run)).await,
            Step::Revert => revert().await,
            Step::Stop => ran(command::stop()).await,
        };
        if let Err(error) = acted {
            if error.is_transient() {
                return Err(error);
            }
            switches
                .publish(&toward, Stage::Done(Err(error.into())))
                .await?;
        }
    }
}

/// Runs `command` to its exit.
async fn ran(command: locket::proc::proc::Command) -> Result<()> {
    Process::start(command).await?.output().await?;
    Ok(())
}

/// Reverts now: starts the rollback's service, then stops its timer.
async fn revert() -> Result<()> {
    for command in command::revert() {
        ran(command).await?;
    }
    Ok(())
}

/// Sets the profile to `target` and installs its boot entry, with `checks`.
async fn commit(target: &StorePath, checks: Checks) -> Result<()> {
    ran(system::set_profile(target)).await?;
    ran(command::boot(target, checks)).await
}

/// Sets the profile to `target`, installs its boot entry, and reboots the host.
async fn boot(target: &StorePath) -> Result<()> {
    commit(target, Checks::Run).await?;
    ran(command::reboot()).await
}

/// Returns the outcome of a commit or a boot that ended `ended`. Where it failed for good, sets
/// the profile back to `previous`, installs its boot entry, and where `activate`, activates it,
/// each skipping `previous`'s checks; the outcome is then why it failed, and why that failed where
/// it did.
///
/// # Errors
///
/// Returns the failure of `ended` that may pass.
async fn undone(
    ended: Result<()>,
    previous: &StorePath,
    activate: bool,
) -> Result<Result<(), SwitchError>> {
    let error = match ended {
        Ok(()) => return Ok(Ok(())),
        Err(error) if error.is_transient() => return Err(error),
        Err(error) => error,
    };
    let restored = async {
        commit(previous, Checks::Skip).await?;
        if activate {
            ran(command::activate(ROLLBACK, PROFILE, Checks::Skip)).await?;
        }
        Ok::<_, Error>(())
    };
    Ok(Err(match restored.await {
        Ok(()) => SwitchError::from(error),
        Err(unrestored) => SwitchError::Revert {
            result: Report::new(&unrestored).to_string(),
        },
    }))
}

/// Observes the host: the systems its links name, its boot, the rollback's units and the one that
/// confirms a counted boot, and whether `target` reboots; `fetched` is whether this round
/// fetched what the host holds.
async fn observe(target: &StorePath, fetched: bool) -> Result<Observed> {
    let Links { current, profile } = Links::read().await?;
    let shown = Process::start(command::show()).await?.output().await?;
    let mut units = switch::units(&String::from_utf8_lossy(&shown));
    let mut unit = |name: &str| units.remove(name).unwrap_or_default();
    let (timer, revert, activation) = (unit(TIMER).unit, unit(REVERT).unit, unit(ACTIVATION));
    let confirmed = unit(CONFIRMED).unit;
    let assessment = Process::start(command::assessment())
        .await?
        .output()
        .await?;
    Ok(Observed {
        current,
        profile,
        boot_id: boot_id().await?,
        fetched,
        reboots: reboots(target).await?,
        timer,
        revert,
        activation: failure(activation).await?,
        boot: String::from_utf8_lossy(&assessment).parse()?,
        confirmed,
    })
}

/// Returns the unit `shown`, failed with the last lines its invocation wrote where it wrote any.
async fn failure(shown: Shown) -> Result<Unit> {
    match shown {
        Shown {
            unit: Unit::Failed(result),
            invocation: Some(invocation),
        } => {
            let lines = Process::start(command::journal(&invocation))
                .await?
                .output()
                .await?;
            let lines = String::from_utf8_lossy(&lines).trim().to_owned();
            Ok(Unit::Failed(if lines.is_empty() { result } else { lines }))
        }
        Shown { unit, .. } => Ok(unit),
    }
}

/// Returns whether the host reaches `target` from the system it runs only by a reboot, as their
/// layouts state; a file the store lacks states none of a layout.
async fn reboots(target: &StorePath) -> Result<bool> {
    let files = Process::start(command::layouts(target))
        .await?
        .output()
        .await?;
    let files = String::from_utf8_lossy(&files);
    let mut read = Vec::new();
    for path in files.lines() {
        let relative = path
            .strip_prefix(STORE)
            .and_then(|path| path.strip_prefix('/'));
        let relative = relative.ok_or_else(|| Error::Invalid {
            what: "store path",
            value: path.to_owned(),
        })?;
        read.push(locket::filesystem::read(STORE, relative).await?);
    }
    match read.as_slice() {
        [bootspec, fstab, to_bootspec, to_fstab] => {
            let running = Layout::read(bootspec.as_deref(), fstab.as_deref())?;
            let to = Layout::read(to_bootspec.as_deref(), to_fstab.as_deref())?;
            Ok(running.reboots(&to))
        }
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
    let read = locket::filesystem::read(RANDOM, BOOT_ID).await?;
    let read = read.map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned());
    read.filter(|boot_id| !boot_id.is_empty())
        .ok_or_else(|| Error::Invalid {
            what: "boot id",
            value: format!("{RANDOM}/{BOOT_ID}"),
        })
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Nixos`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Nixos;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:nixos-component/nixos",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:keyvalue/store@0.1.0": ::locket::keyvalue::store,
            "locket:keyvalue/atomics@0.1.0": ::locket::keyvalue::atomics,
            "locket:proc/proc@1.0.0": ::locket::proc::proc,
            "locket:nix/store@1.0.0": ::nix_store::store::nix::store,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Nixos with_types_in self);
}
