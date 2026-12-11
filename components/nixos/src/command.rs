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
use nix_store::proc::command;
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

/// Returns the command that describes the trial's units and the service that confirms a counted
/// boot: their state, their result and their invocation.
pub(crate) fn show() -> Command {
    let property = "--property=Id,ActiveState,Result,InvocationID";
    command(
        SYSTEMCTL,
        arguments(["show", property, TIMER, REVERT, ACTIVATION, CONFIRMED]),
    )
}

/// Returns the command that prints the assessment of the boot the host runs.
pub(crate) fn assessment() -> Command {
    command(SYSTEMD_BLESS_BOOT, arguments(["status"]))
}

/// Returns the command that confirms the counted boot the host runs.
pub(crate) fn confirm() -> Command {
    command(SYSTEMCTL, arguments(["start", CONFIRMED]))
}

/// Returns the command that prints the last lines the unit's invocation `invocation` wrote.
pub(crate) fn journal(invocation: &str) -> Command {
    let matched = format!("_SYSTEMD_INVOCATION_ID={invocation}");
    let lines = format!("--lines={LINES}");
    let options = ["--output=cat", "--no-pager", "--quiet", &lines];
    command(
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
    command(READLINK, words)
}

/// Returns the command that resets `units` from failed.
pub(crate) fn reset(units: &[&str]) -> Command {
    command(
        SYSTEMCTL,
        arguments(["reset-failed"].into_iter().chain(units.iter().copied())),
    )
}

/// Returns the command that starts the trial: its timer, which after `period` starts its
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
    command(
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
    command(SYSTEMD_RUN, arguments(words))
}

/// Returns the commands that revert now: start the trial's service, then stop its timer.
pub(crate) fn revert() -> [Command; 2] {
    [command(SYSTEMCTL, arguments(["start", REVERT])), stop()]
}

/// Returns the command that stops the trial's timer.
pub(crate) fn stop() -> Command {
    command(SYSTEMCTL, arguments(["stop", TIMER]))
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
    command(SYSTEMD_RUN, arguments(words))
}

/// Returns the command that reboots the host.
pub(crate) fn reboot() -> Command {
    command(SYSTEMCTL, arguments(["reboot"]))
}

#[cfg(test)]
mod tests {
    use schema_test::test::path;

    use super::*;

    /// Returns `command`: its program, then each argument.
    fn words(command: Command) -> Vec<String> {
        [command.program]
            .into_iter()
            .chain(command.arguments)
            .collect()
    }

    #[test]
    fn the_trial_s_units_are_shown_and_a_failed_activation_s_lines_read_from_the_journal() {
        let property = "--property=Id,ActiveState,Result,InvocationID";
        let units = [TIMER, REVERT, ACTIVATION, CONFIRMED];
        assert_eq!(
            words(show()),
            [&["systemctl", "show", property][..], &units].concat()
        );
        let lines = format!("--lines={LINES}");
        assert_eq!(
            words(journal("0b5e0a1d")),
            [
                "journalctl",
                "_SYSTEMD_INVOCATION_ID=0b5e0a1d",
                "--output=cat",
                "--no-pager",
                "--quiet",
                lines.as_str(),
            ]
        );
    }

    #[test]
    fn each_system_s_layout_is_read_through_its_links_whether_or_not_it_exists() {
        let target = path("system-guest-1");
        let (boot, fstab) = (format!("{target}/{BOOTSPEC}"), format!("{target}/{FSTAB}"));
        let (running_boot, running_fstab) = (
            format!("{CURRENT}/{BOOTSPEC}"),
            format!("{CURRENT}/{FSTAB}"),
        );
        assert_eq!(
            words(layouts(&target)),
            [
                "readlink",
                "-m",
                running_boot.as_str(),
                running_fstab.as_str(),
                boot.as_str(),
                fstab.as_str(),
            ]
        );
    }

    #[test]
    fn a_counted_boot_is_assessed_by_systemd_bless_boot_and_confirmed_by_starting_a_unit() {
        assert_eq!(words(assessment()), ["systemd-bless-boot", "status"]);
        assert_eq!(words(confirm()), ["systemctl", "start", CONFIRMED]);
    }

    #[test]
    fn a_trial_reverts_to_the_profile_s_system_after_its_period_unless_stopped() {
        assert_eq!(
            words(reset(&[ACTIVATION, REVERT])),
            ["systemctl", "reset-failed", ACTIVATION, REVERT]
        );
        let period = ConfirmTimeout(std::time::Duration::from_mins(10));
        let revert_to = format!("{PROFILE}/bin/switch-to-configuration");
        assert_eq!(
            words(trial(period)),
            [
                "systemd-run",
                "--unit=locket-rollback",
                "--on-active=600",
                "--timer-property=RemainAfterElapse=no",
                "--service-type=exec",
                "--quiet",
                "--setenv=NIXOS_NO_CHECK=1",
                revert_to.as_str(),
                "test",
            ]
        );
        let [start, stopped] = revert();
        assert_eq!(words(start), ["systemctl", "start", REVERT]);
        assert_eq!(words(stopped), ["systemctl", "stop", TIMER]);
    }

    #[test]
    fn a_system_is_activated_by_its_own_switch_to_configuration_in_a_transient_unit() {
        let target = path("system-guest-1");
        let activated = format!("{target}/bin/switch-to-configuration");
        assert_eq!(
            words(activate(crate::switch::SWITCH, &target.0, Checks::Run)),
            [
                "systemd-run",
                "--unit=locket-switch",
                "--service-type=exec",
                "--quiet",
                activated.as_str(),
                "test",
            ]
        );
        let reverted = format!("{PROFILE}/bin/switch-to-configuration");
        assert_eq!(
            words(activate(ROLLBACK, PROFILE, Checks::Skip)),
            [
                "systemd-run",
                "--unit=locket-rollback",
                "--service-type=exec",
                "--quiet",
                "--setenv=NIXOS_NO_CHECK=1",
                reverted.as_str(),
                "test",
            ]
        );
    }

    #[test]
    fn a_boot_entry_is_installed_in_a_unit_waited_for_then_the_host_rebooted() {
        let target = path("system-guest-1");
        let installed = format!("{target}/bin/switch-to-configuration");
        assert_eq!(
            words(boot(&target, Checks::Run)),
            [
                "systemd-run",
                "--unit=locket-boot",
                "--wait",
                "--pipe",
                "--collect",
                "--service-type=exec",
                "--quiet",
                installed.as_str(),
                "boot",
            ]
        );
        assert_eq!(words(reboot()), ["systemctl", "reboot"]);
    }
}
