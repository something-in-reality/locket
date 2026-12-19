//! `nixos`: switches a NixOS host to the system configured in the declaration, with a rollback
//! that reverts an unconfirmed switch, and confirms each counted boot of the host.
//!
//! Its `wasi:cli/run` follows its kernel's declarations ([`system::reconcile`]). For each
//! declaration that becomes the newest, it switches the host with [`host::switch`] on the
//! platform `Nixos`. It observes the host (the systems its links point to, its boot id, the
//! assessment of its boot and whether the boot is confirmed, the rollback's units, and the
//! layouts of the running system and the target system), performs the step returned by
//! `switch::next` through `proc`, and observes again, until no step remains. A step that fails
//! permanently fails the switch, which is published with the last output of the program, or, for
//! the activation's unit, the last lines of its file in `/var/log/locket`. A switch
//! first fetches what the declaration installs on the host, from nix's substituters and then the
//! builder. A fetch that fails transiently is retried after a backoff, with the switch still
//! `Fetching`, and a rejection from the builder ends the switch. A failed confirmation ends the
//! round without publishing anything, so the boot it would have confirmed falls back.
//!
//! Each round first places the host's sealed files, and their token files are kept fresh beside
//! the rounds ([`system::secrets`]).
//!
//! Its setting `CONFIRM_TIMEOUT` is the confirm timeout.

mod command;
mod layout;
mod switch;

use std::sync::Arc;

use bindings::exports::wasi::cli::run;
use locket::Declared;
use locket::schema::nix::{Stage, StorePath, SwitchError};
use locket::schema::{Report, Transient as _};
use locket::{Process, setting};
use system::host::{self, Acted, Links, PROFILE, Platform, Step, taken};
use system::{Error, Result};

use crate::command::Checks;
use crate::layout::Layout;
use crate::switch::{
    ACTIVATION, Act, CONFIRM_TIMEOUT, CONFIRMED, ConfirmTimeout, Observed, REVERT, ROLLBACK, RUN,
    SWITCH, TIMER, Unit,
};

/// The directory of the store.
const STORE: &str = "/nix/store";

/// The directory of Linux's random number interface.
const RANDOM: &str = "/proc/sys/kernel/random";

/// The file in [`RANDOM`] that contains the boot id.
const BOOT_ID: &str = "boot_id";

/// The component: it exports `wasi:cli/run`.
struct Component;

impl run::Guest for Component {
    async fn run() -> std::result::Result<(), ()> {
        let switching = system::reconcile("switching the host", round);
        let Err(error) = system::secrets::refreshing(switching).await;
        eprintln!("nixos stopped: {}", Report::new(&error));
        Err(())
    }
}

/// Places the host's sealed files, then switches the host to the system configured in
/// `declared`, until no step remains.
async fn round(declared: Arc<Declared>) -> Result<()> {
    system::secrets::placed().await;
    let period: ConfirmTimeout = setting(CONFIRM_TIMEOUT)?;
    host::switch(Nixos { period }, &declared).await
}

/// The NixOS platform used by a round to switch a host, with the rollback's [`ConfirmTimeout`].
struct Nixos {
    /// How long a switch waits for its confirmation before it reverts.
    period: ConfirmTimeout,
}

impl Platform for Nixos {
    type Observed = Observed;
    type Act = Act;

    async fn observe(
        &mut self,
        _: u64,
        system: &StorePath,
        links: Links,
        fetched: bool,
    ) -> Result<Observed> {
        observe(system, links, fetched).await
    }

    fn next(system: &StorePath, stage: Option<&Stage>, observed: &Observed) -> Step<Act> {
        switch::next(system, stage, observed)
    }

    async fn act(&mut self, _: u64, act: Act) -> Result<Acted> {
        match act {
            Act::Commit { system, previous } => {
                let committed = commit(&system, Checks::Run).await;
                Ok(Acted::Done(undone(committed, &previous, true).await?))
            }
            Act::Boot { system, previous } => {
                match undone(boot(&system).await, &previous, false).await? {
                    Ok(()) => Ok(Acted::Rebooting),
                    failed => Ok(Acted::Done(failed)),
                }
            }
            Act::Confirm => {
                locket::filesystem::write(RUN, CONFIRMED, &[]).await?;
                Ok(Acted::Observe)
            }
            Act::Restore { current } => taken(commit(&current, Checks::Skip).await),
            Act::Reset(units) => taken(ran(command::reset(&units)).await),
            Act::Try => taken(ran(command::trial(self.period)).await),
            Act::Activate(system) => {
                taken(ran(command::activate(SWITCH, system.as_str(), Checks::Run)).await)
            }
            Act::Revert => taken(revert().await),
            Act::Stop => taken(ran(command::stop()).await),
        }
    }
}

/// Runs `command` until it exits.
async fn ran(command: locket::proc::Command) -> Result<()> {
    Process::start(command).await?.output().await?;
    Ok(())
}

/// Reverts immediately: starts the rollback's service, then stops its timer.
async fn revert() -> Result<()> {
    for command in command::revert() {
        ran(command).await?;
    }
    Ok(())
}

/// Sets the profile to `target` and installs its boot entry, with `checks`.
async fn commit(target: &StorePath, checks: Checks) -> Result<()> {
    ran(host::set_profile(target)).await?;
    ran(command::boot(target, checks)).await
}

/// Sets the profile to `target`, installs its boot entry, and reboots the host.
async fn boot(target: &StorePath) -> Result<()> {
    commit(target, Checks::Run).await?;
    ran(command::reboot()).await
}

/// Returns the outcome of a commit or boot whose result is `ended`. If it failed permanently,
/// sets the profile back to `previous`, installs its boot entry, and, if `activate` is true,
/// activates it, skipping `previous`'s checks each time. The outcome is then the reason the commit
/// or boot failed, or the reason the restore failed if it did.
///
/// # Errors
///
/// Returns the error of `ended` if it is transient.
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

/// Observes the host: the systems its `links` point to, its boot and whether the boot is
/// confirmed, the rollback's units, and whether switching to `target` requires a reboot.
/// `fetched` is whether this round fetched everything the host needs.
async fn observe(target: &StorePath, links: Links, fetched: bool) -> Result<Observed> {
    let Links { current, profile } = links;
    let shown = Process::start(command::show()).await?.output().await?;
    let mut units = switch::units(&String::from_utf8_lossy(&shown));
    let mut unit = |name: &str| units.remove(name).unwrap_or_default();
    let (timer, revert, activation) = (unit(TIMER), unit(REVERT), unit(ACTIVATION));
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
        confirmed: locket::filesystem::read(RUN, CONFIRMED).await?.is_some(),
    })
}

/// Returns the activation's unit, which is `unit`. A failed activation carries the last lines
/// of its log, if it wrote any.
async fn failure(unit: Unit) -> Result<Unit> {
    match unit {
        Unit::Failed(result) => {
            let lines = system::log::last(&command::log(SWITCH)).await?;
            Ok(Unit::Failed(if lines.is_empty() { result } else { lines }))
        }
        unit => Ok(unit),
    }
}

/// Returns whether switching from the running system to `target` requires a reboot, according
/// to their layouts. A layout file missing from the store contributes nothing to the layout.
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

/// Returns the id of the host's current boot.
///
/// # Errors
///
/// Returns [`Error::Invalid`] if the kernel does not provide one.
async fn boot_id() -> Result<String> {
    let read = locket::filesystem::read(RANDOM, BOOT_ID).await?;
    let read = read.map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned());
    read.filter(|boot_id| !boot_id.is_empty())
        .ok_or_else(|| Error::Invalid {
            what: "boot id",
            value: format!("{RANDOM}/{BOOT_ID}"),
        })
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
        world: "locket:nixos-component/nixos",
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
