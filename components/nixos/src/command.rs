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
pub const SYSTEMCTL: &str = "systemctl";

/// The program that starts a transient unit.
pub const SYSTEMD_RUN: &str = "systemd-run";

/// systemd's journal.
pub const JOURNALCTL: &str = "journalctl";

/// The program that prints the assessment of the boot the host runs, which the kernel's unit
/// finds on its `PATH`.
pub const SYSTEMD_BLESS_BOOT: &str = "systemd-bless-boot";

/// The transient unit that installs a system's boot entry.
pub const BOOT: &str = "locket-boot";

/// Whether `switch-to-configuration` runs the system's pre-switch checks
/// (`system.preSwitchChecks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checks {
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
pub fn show() -> Command {
    let property = "--property=Id,ActiveState,Result,InvocationID";
    command(
        SYSTEMCTL,
        arguments(["show", property, TIMER, REVERT, ACTIVATION, CONFIRMED]),
    )
}

/// Returns the command that prints the assessment of the boot the host runs.
pub fn assessment() -> Command {
    command(SYSTEMD_BLESS_BOOT, arguments(["status"]))
}

/// Returns the command that confirms the counted boot the host runs.
pub fn confirm() -> Command {
    command(SYSTEMCTL, arguments(["start", CONFIRMED]))
}

/// Returns the command that prints the last lines the unit's invocation `invocation` wrote.
pub fn journal(invocation: &str) -> Command {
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
pub fn layouts(target: &StorePath) -> Command {
    let files = [CURRENT, target.0.as_str()]
        .into_iter()
        .flat_map(|system| [BOOTSPEC, FSTAB].map(|file| format!("{system}/{file}")));
    let words = ["-m".to_owned()].into_iter().chain(files);
    command(READLINK, words)
}

/// Returns the command that resets `units` from failed.
pub fn reset(units: &[&str]) -> Command {
    command(
        SYSTEMCTL,
        arguments(["reset-failed"].into_iter().chain(units.iter().copied())),
    )
}

/// Returns the command that starts the trial: its timer, which after `period` starts its
/// service, which activates the system the profile names, skipping its checks.
pub fn trial(period: ConfirmTimeout) -> Command {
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
pub fn activate(unit: &str, system: &str, checks: Checks) -> Command {
    let (unit, activate) = (format!("--unit={unit}"), switch_to_configuration(system));
    let words = [unit.as_str(), "--service-type=exec", "--quiet"]
        .into_iter()
        .chain(checks.options().iter().copied())
        .chain([activate.as_str(), "test"]);
    command(SYSTEMD_RUN, arguments(words))
}

/// Returns the commands that revert now: start the trial's service, then stop its timer.
pub fn revert() -> [Command; 2] {
    [command(SYSTEMCTL, arguments(["start", REVERT])), stop()]
}

/// Returns the command that stops the trial's timer.
pub fn stop() -> Command {
    command(SYSTEMCTL, arguments(["stop", TIMER]))
}

/// Returns the command that installs the boot entry of `system`, which the profile names, as the
/// default, with `checks`, and returns once it is installed, with its output.
pub fn boot(system: &StorePath, checks: Checks) -> Command {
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
pub fn reboot() -> Command {
    command(SYSTEMCTL, arguments(["reboot"]))
}

#[cfg(test)]
mod tests {
    use expect_test::{Expect, expect};

    use super::*;

    const NEW: &str = "/nix/store/11111111111111111111111111111111-nixos-system-york";

    /// Asserts `command` is `expected`: its program, then each argument, one per line.
    fn check(command: Command, expected: Expect) {
        let words: Vec<String> = [command.program]
            .into_iter()
            .chain(command.arguments)
            .collect();
        expected.assert_eq(&words.join("\n"));
    }

    #[test]
    fn the_trial_s_units_are_shown_and_a_failed_activation_s_lines_read_from_the_journal() {
        check(
            show(),
            expect![[r#"
            systemctl
            show
            --property=Id,ActiveState,Result,InvocationID
            locket-rollback.timer
            locket-rollback.service
            locket-switch.service
            locket-confirmed.service"#]],
        );
        check(
            journal("0b5e0a1d"),
            expect![[r#"
            journalctl
            _SYSTEMD_INVOCATION_ID=0b5e0a1d
            --output=cat
            --no-pager
            --quiet
            --lines=25"#]],
        );
    }

    #[test]
    fn each_system_s_layout_is_read_through_its_links_whether_or_not_it_exists() {
        check(
            layouts(&StorePath(NEW.into())),
            expect![[r#"
            readlink
            -m
            /run/current-system/boot.json
            /run/current-system/etc/fstab
            /nix/store/11111111111111111111111111111111-nixos-system-york/boot.json
            /nix/store/11111111111111111111111111111111-nixos-system-york/etc/fstab"#]],
        );
    }

    #[test]
    fn a_counted_boot_is_assessed_by_systemd_bless_boot_and_confirmed_by_starting_a_unit() {
        check(
            assessment(),
            expect![[r#"
            systemd-bless-boot
            status"#]],
        );
        check(
            confirm(),
            expect![[r#"
            systemctl
            start
            locket-confirmed.service"#]],
        );
    }

    #[test]
    fn a_trial_reverts_to_the_profile_s_system_after_its_period_unless_stopped() {
        check(
            reset(&[ACTIVATION, REVERT]),
            expect![[r#"
            systemctl
            reset-failed
            locket-switch.service
            locket-rollback.service"#]],
        );
        check(
            trial(ConfirmTimeout(std::time::Duration::from_mins(10))),
            expect![[r#"
            systemd-run
            --unit=locket-rollback
            --on-active=600
            --timer-property=RemainAfterElapse=no
            --service-type=exec
            --quiet
            --setenv=NIXOS_NO_CHECK=1
            /nix/var/nix/profiles/system/bin/switch-to-configuration
            test"#]],
        );
        let [start, stopped] = revert();
        check(
            start,
            expect![[r#"
            systemctl
            start
            locket-rollback.service"#]],
        );
        check(
            stopped,
            expect![[r#"
            systemctl
            stop
            locket-rollback.timer"#]],
        );
    }

    #[test]
    fn a_system_is_activated_by_its_own_switch_to_configuration_in_a_transient_unit() {
        check(
            activate(crate::switch::SWITCH, NEW, Checks::Run),
            expect![[r#"
            systemd-run
            --unit=locket-switch
            --service-type=exec
            --quiet
            /nix/store/11111111111111111111111111111111-nixos-system-york/bin/switch-to-configuration
            test"#]],
        );
        check(
            activate(ROLLBACK, PROFILE, Checks::Skip),
            expect![[r#"
            systemd-run
            --unit=locket-rollback
            --service-type=exec
            --quiet
            --setenv=NIXOS_NO_CHECK=1
            /nix/var/nix/profiles/system/bin/switch-to-configuration
            test"#]],
        );
    }

    #[test]
    fn a_boot_entry_is_installed_in_a_unit_waited_for_then_the_host_rebooted() {
        check(
            boot(&StorePath(NEW.into()), Checks::Run),
            expect![[r#"
            systemd-run
            --unit=locket-boot
            --wait
            --pipe
            --collect
            --service-type=exec
            --quiet
            /nix/store/11111111111111111111111111111111-nixos-system-york/bin/switch-to-configuration
            boot"#]],
        );
        check(
            reboot(),
            expect![[r#"
            systemctl
            reboot"#]],
        );
    }
}
