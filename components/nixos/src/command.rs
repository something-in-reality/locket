//! The commands a NixOS host's switch runs beside those of [`nix_store::system`]: systemd's, the
//! assessment of the boot the host runs, and the readlink of each system's
//! [`layout`](crate::layout).
//!
//! A system is activated by its own `switch-to-configuration`, in a transient unit that
//! `systemd-run` starts, as `nixos-rebuild` runs it, so an activation outlives the kernel it
//! restarts. A switch to a system runs its pre-switch checks; a way back to the system before
//! skips them ([`Checks`]), so nothing refuses it.

use locket::proc::proc::Command;
use locket::schema::nix::StorePath;
use nix_store::log::LINES;
use nix_store::system::{CURRENT, PROFILE, READLINK};

use crate::layout::{BOOTSPEC, FSTAB};
use crate::switch::{ACTIVATION, CONFIRMED, ConfirmTimeout, REVERT, ROLLBACK, TIMER};

/// systemd's manager.
pub(crate) const SYSTEMCTL: &str = "systemctl";

/// The program that starts a transient unit.
pub(crate) const SYSTEMD_RUN: &str = "systemd-run";

/// systemd's journal.
pub(crate) const JOURNALCTL: &str = "journalctl";

/// The program that prints the assessment of the boot the host runs, which the kernel's unit
/// finds on its `PATH`.
pub(crate) const SYSTEMD_BLESS_BOOT: &str = "systemd-bless-boot";

/// The transient unit that installs a system's boot entry.
pub(crate) const BOOT: &str = "locket-boot";

/// Whether `switch-to-configuration` runs the system's pre-switch checks
/// (`system.preSwitchChecks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Checks {
    /// Runs them: a switch to the system the declaration states.
    Run,
    /// Skips them, as `NIXOS_NO_CHECK=1` does: a way back to the system before.
    Skip,
}

impl Checks {
    /// Returns the options of `systemd-run` that give the unit's `switch-to-configuration` its
    /// checks.
    fn options(self) -> &'static [&'static str] {
        match self {
            Checks::Run => &[],
            Checks::Skip => &["--setenv=NIXOS_NO_CHECK=1"],
        }
    }
}

/// Returns `words` as owned arguments.
fn arguments<'a>(words: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    words.into_iter().map(str::to_owned).collect()
}

/// Returns the `switch-to-configuration` of `system`, a toplevel or a profile.
fn switch_to_configuration(system: &str) -> String {
    format!("{system}/bin/switch-to-configuration")
}

/// Returns the command that describes the rollback's units and the service that confirms a counted
/// boot: their state, their result and their invocation.
pub(crate) fn show() -> Command {
    let property = "--property=Id,ActiveState,Result,InvocationID";
    Command::new(
        SYSTEMCTL,
        arguments(["show", property, TIMER, REVERT, ACTIVATION, CONFIRMED]),
    )
}

/// Returns the command that prints the assessment of the boot the host runs.
pub(crate) fn assessment() -> Command {
    Command::new(SYSTEMD_BLESS_BOOT, arguments(["status"]))
}

/// Returns the command that confirms the counted boot the host runs.
pub(crate) fn confirm() -> Command {
    Command::new(SYSTEMCTL, arguments(["start", CONFIRMED]))
}

/// Returns the command that prints the last lines the unit's invocation `invocation` wrote.
pub(crate) fn journal(invocation: &str) -> Command {
    let matched = format!("_SYSTEMD_INVOCATION_ID={invocation}");
    let lines = format!("--lines={LINES}");
    let options = ["--output=cat", "--no-pager", "--quiet", &lines];
    Command::new(
        JOURNALCTL,
        arguments([matched.as_str()].into_iter().chain(options)),
    )
}

/// Returns the command that prints the files that state the layouts of the system the host runs
/// and of `target`, each resolved whole, one per line, whether or not it exists: the bootspec and
/// the fstab of each, in that order.
pub(crate) fn layouts(target: &StorePath) -> Command {
    let files = [CURRENT, target.0.as_str()]
        .into_iter()
        .flat_map(|system| [BOOTSPEC, FSTAB].map(|file| format!("{system}/{file}")));
    let words = ["-m".to_owned()].into_iter().chain(files);
    Command::new(READLINK, words)
}

/// Returns the command that resets `units` from failed.
pub(crate) fn reset(units: &[&str]) -> Command {
    Command::new(
        SYSTEMCTL,
        arguments(["reset-failed"].into_iter().chain(units.iter().copied())),
    )
}

/// Returns the command that starts the rollback: its timer, which after `period` starts its
/// service, which activates the system the profile names, skipping its checks.
pub(crate) fn trial(period: ConfirmTimeout) -> Command {
    let (unit, after) = (
        format!("--unit={ROLLBACK}"),
        format!("--on-active={}", period.0.as_secs()),
    );
    let revert = switch_to_configuration(PROFILE);
    let options = [
        "--timer-property=RemainAfterElapse=no",
        "--service-type=exec",
        "--quiet",
    ];
    let words = [unit.as_str(), &after]
        .into_iter()
        .chain(options)
        .chain(Checks::Skip.options().iter().copied());
    Command::new(
        SYSTEMD_RUN,
        arguments(words.chain([revert.as_str(), "test"])),
    )
}

/// Returns the command that activates `system`, a toplevel or a profile, in the transient unit
/// `unit`, with `checks`, and returns once the unit has started.
pub(crate) fn activate(unit: &str, system: &str, checks: Checks) -> Command {
    let (unit, activate) = (format!("--unit={unit}"), switch_to_configuration(system));
    let words = [unit.as_str(), "--service-type=exec", "--quiet"]
        .into_iter()
        .chain(checks.options().iter().copied())
        .chain([activate.as_str(), "test"]);
    Command::new(SYSTEMD_RUN, arguments(words))
}

/// Returns the commands that revert now: start the rollback's service, then stop its timer.
pub(crate) fn revert() -> [Command; 2] {
    [
        Command::new(SYSTEMCTL, arguments(["start", REVERT])),
        stop(),
    ]
}

/// Returns the command that stops the rollback's timer.
pub(crate) fn stop() -> Command {
    Command::new(SYSTEMCTL, arguments(["stop", TIMER]))
}

/// Returns the command that installs the boot entry of `system`, which the profile names, as the
/// default, with `checks`, and returns once it is installed, with its output.
pub(crate) fn boot(system: &StorePath, checks: Checks) -> Command {
    let (unit, install) = (format!("--unit={BOOT}"), switch_to_configuration(&system.0));
    let options = [
        "--wait",
        "--pipe",
        "--collect",
        "--service-type=exec",
        "--quiet",
    ];
    let words = [unit.as_str()]
        .into_iter()
        .chain(options)
        .chain(checks.options().iter().copied())
        .chain([install.as_str(), "boot"]);
    Command::new(SYSTEMD_RUN, arguments(words))
}

/// Returns the command that reboots the host.
pub(crate) fn reboot() -> Command {
    Command::new(SYSTEMCTL, arguments(["reboot"]))
}
