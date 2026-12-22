//! The commands that a NixOS host's switch runs in addition to those of [`system::host`]:
//! systemd commands, the assessment of the host's current boot, and the readlink of each system's
//! [`layout`](crate::layout).
//!
//! A system is activated by its own `switch-to-configuration`, in a transient unit started by
//! `systemd-run` as `nixos-rebuild` does, so an activation survives the kernel it restarts. The
//! unit writes its output to its file in [`LOGS`], which the switch reads when the unit fails
//! ([`log`]). A switch to a new system runs its pre-switch checks; a switch back to the previous
//! system skips them ([`Checks`]), so the checks cannot block it.

use locket::Command;
use locket::schema::nix::StorePath;
use system::host::{CURRENT, PROFILE};
use system::log::LOGS;
use system::store::READLINK;

use crate::layout::{BOOTSPEC, FSTAB};
use crate::switch::{ACTIVATION, ConfirmTimeout, REVERT, ROLLBACK, SWITCH, TIMER};

/// The systemd control program.
pub(crate) const SYSTEMCTL: &str = "systemctl";

/// The program that starts a transient unit.
pub(crate) const SYSTEMD_RUN: &str = "systemd-run";

/// The program that prints the assessment of the host's current boot. The kernel's unit finds it
/// on its `PATH`.
pub(crate) const SYSTEMD_BLESS_BOOT: &str = "systemd-bless-boot";

/// The transient unit that installs a system's boot entry.
pub(crate) const BOOT: &str = "locket-boot";

/// Whether `switch-to-configuration` runs the system's pre-switch checks
/// (`system.preSwitchChecks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Checks {
    /// Runs the checks, for a switch to the system configured in the declaration.
    Run,
    /// Skips the checks, as `NIXOS_NO_CHECK=1` does, for a switch back to the previous system.
    Skip,
}

impl Checks {
    /// Returns the `systemd-run` options that apply these checks to the unit's
    /// `switch-to-configuration`.
    fn options(self) -> &'static [&'static str] {
        match self {
            Checks::Run => &[],
            Checks::Skip => &["--setenv=NIXOS_NO_CHECK=1"],
        }
    }
}

/// Returns the path of the `switch-to-configuration` of `system`, a toplevel or a profile.
fn switch_to_configuration(system: &str) -> String {
    format!("{system}/bin/switch-to-configuration")
}

/// Returns the command that describes the rollback's units and the activation's unit, with the
/// state and result of each.
pub(crate) fn show() -> Command {
    let property = "--property=Id,ActiveState,Result";
    Command::new(SYSTEMCTL, ["show", property, TIMER, REVERT, ACTIVATION])
}

/// Returns the command that prints the assessment of the host's current boot.
pub(crate) fn assessment() -> Command {
    Command::new(SYSTEMD_BLESS_BOOT, ["status"])
}

/// Returns the name of the file in [`LOGS`] to which the transient unit `unit` writes its
/// standard output and standard error.
pub(crate) fn log(unit: &str) -> String {
    format!("{unit}.log")
}

/// Returns the command that prints the paths of the files declaring the layouts of the running
/// system and of `target`, fully resolved, one per line, whether or not each exists: the bootspec
/// and then the fstab of each system.
pub(crate) fn layouts(target: &StorePath) -> Command {
    let files = [CURRENT, target.as_str()]
        .into_iter()
        .flat_map(|system| [BOOTSPEC, FSTAB].map(|file| format!("{system}/{file}")));
    let words = ["-m".to_owned()].into_iter().chain(files);
    Command::new(READLINK, words)
}

/// Returns the command that resets the failed state of `units`.
pub(crate) fn reset(units: &[&str]) -> Command {
    Command::new(
        SYSTEMCTL,
        ["reset-failed"].into_iter().chain(units.iter().copied()),
    )
}

/// Returns the command that starts the rollback's timer. After `period`, the timer starts the
/// rollback's service, which activates the system the profile points to, skipping its checks.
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
    Command::new(SYSTEMD_RUN, words.chain([revert.as_str(), "test"]))
}

/// Returns the command that activates `system` under the rollback that starts after `period`.
///
/// `switch-to-configuration` fails at once while another runs, the rollback's too. So systemd ends an
/// activation that takes nine tenths of `period`, and it fails, before the rollback starts.
pub(crate) fn switch(system: &StorePath, period: ConfirmTimeout) -> Command {
    let limit = (period.0 * 9 / 10).as_secs();
    let limit = format!("--property=RuntimeMaxSec={limit}");
    activate(SWITCH, system.as_str(), &[&limit])
}

/// Returns the command that activates the system the profile points to, skipping its checks, in the
/// rollback's unit. It has no limit: nothing comes after it.
pub(crate) fn restore() -> Command {
    activate(ROLLBACK, PROFILE, Checks::Skip.options())
}

/// Returns the command that activates `system`, a toplevel or a profile, in the transient unit
/// `unit`, with `options`, and returns once the unit has started. The unit replaces its file in
/// [`LOGS`] with its standard output and standard error.
fn activate(unit: &str, system: &str, options: &[&str]) -> Command {
    let file = format!("{LOGS}/{}", log(unit));
    let output = [
        format!("--property=StandardOutput=truncate:{file}"),
        format!("--property=StandardError=truncate:{file}"),
    ];
    let (unit, activate) = (format!("--unit={unit}"), switch_to_configuration(system));
    let words = [unit.as_str(), "--service-type=exec", "--quiet"]
        .into_iter()
        .chain(output.iter().map(String::as_str))
        .chain(options.iter().copied())
        .chain([activate.as_str(), "test"]);
    Command::new(SYSTEMD_RUN, words)
}

/// Returns the commands that revert immediately: start the rollback's service, then stop its
/// timer.
pub(crate) fn revert() -> [Command; 2] {
    [Command::new(SYSTEMCTL, ["start", REVERT]), stop()]
}

/// Returns the command that stops the rollback's timer.
pub(crate) fn stop() -> Command {
    Command::new(SYSTEMCTL, ["stop", TIMER])
}

/// Returns the command that installs the boot entry of `system`, which the profile points to, as
/// the default, with `checks`. The command returns once the entry is installed, with its output.
pub(crate) fn boot(system: &StorePath, checks: Checks) -> Command {
    let (unit, install) = (
        format!("--unit={BOOT}"),
        switch_to_configuration(system.as_str()),
    );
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
    Command::new(SYSTEMD_RUN, words)
}

/// Returns the command that reboots the host.
pub(crate) fn reboot() -> Command {
    Command::new(SYSTEMCTL, ["reboot"])
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn an_activation_ends_before_the_rollback_starts() {
        let period = ConfirmTimeout(Duration::from_secs(600));
        let system: StorePath = "/nix/store/00000000000000000000000000000000-new"
            .parse()
            .expect("a store path");
        let has = |command: Command, word: &str| command.arguments.iter().any(|arg| arg == word);
        assert!(has(trial(period), "--on-active=600"));
        assert!(has(switch(&system, period), "--property=RuntimeMaxSec=540"));
    }
}
