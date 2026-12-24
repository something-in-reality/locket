//! The commands of a switch. A system is activated by its own `switch-to-configuration`, in a
//! transient unit of `systemd-run` as `nixos-rebuild` does it, so an activation survives the kernel
//! that it restarts, and what it writes is in its file in [`LOGS`].

use host::log::LOGS;
use host::store::READLINK;
use host::{CURRENT, PROFILE};
use locket::Command;
use locket::schema::nix::{NIXOS, StorePath};

use crate::boots::{BOOTSPEC, FSTAB};
use crate::switch::{ACTIVATION, CHECK, ConfirmTimeout, REVERT, ROLLBACK, SWITCH, TIMER};

pub(crate) const SYSTEMCTL: &str = "systemctl";

pub(crate) const SYSTEMD_RUN: &str = "systemd-run";

pub(crate) const BOOT: &str = "locket-boot";

/// Whether a switch runs the system's `system.preSwitchChecks`. One back to the previous system
/// skips them, so that they cannot block it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Checks {
    Run,
    Skip,
}

impl Checks {
    fn options(self) -> &'static [&'static str] {
        match self {
            Checks::Run => &[],
            Checks::Skip => &["--setenv=NIXOS_NO_CHECK=1"],
        }
    }
}

fn switch_to_configuration(system: &str) -> String {
    format!("{system}/bin/switch-to-configuration")
}

pub(crate) fn show() -> Command {
    let property = "--property=Id,ActiveState,Result";
    Command::new(SYSTEMCTL, ["show", property, TIMER, REVERT, ACTIVATION])
}

/// Returns the command that prints the number of [`CHECK`]'s job, which systemd queues with the
/// boot, or nothing once the check has ended.
pub(crate) fn checking() -> Command {
    Command::new(SYSTEMCTL, ["show", "--property=Job", "--value", CHECK])
}

/// Returns the command that prints the path of this component's file in the system that the host runs.
pub(crate) fn installed() -> Command {
    let file = format!("{CURRENT}/etc/locket/components/{NIXOS}.json");
    Command::new(READLINK, ["-f".to_owned(), file])
}

pub(crate) fn log(unit: &str) -> String {
    format!("{unit}.log")
}

/// Returns the command that prints a line for the bootspec and one for the fstab of `system`, a
/// toplevel or a link to one: the path that it resolves to, whether or not it exists.
pub(crate) fn boots(system: &str) -> Command {
    let files = [BOOTSPEC, FSTAB].map(|file| format!("{system}/{file}"));
    Command::new(READLINK, ["-m".to_owned()].into_iter().chain(files))
}

pub(crate) fn reset(units: &[&str]) -> Command {
    Command::new(
        SYSTEMCTL,
        ["reset-failed"].into_iter().chain(units.iter().copied()),
    )
}

/// Returns the command that starts the rollback's timer, whose service activates the system that
/// the profile names, after `period`.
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
/// `switch-to-configuration` fails at once while another runs, the rollback's too, so systemd ends
/// the activation before that starts.
pub(crate) fn switch(system: &StorePath, period: ConfirmTimeout) -> Command {
    let limit = (period.0 * 9 / 10).as_secs();
    let limit = format!("--property=RuntimeMaxSec={limit}");
    activate(SWITCH, system.as_str(), &[&limit])
}

/// Returns the command that activates the system that the profile names, in the rollback's unit. It
/// has no limit, as nothing comes after it.
pub(crate) fn restore() -> Command {
    activate(ROLLBACK, PROFILE, Checks::Skip.options())
}

/// Returns the command that activates `system`, a toplevel or a profile, in the unit `unit`, and
/// ends once that has started.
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

pub(crate) fn revert() -> [Command; 2] {
    [Command::new(SYSTEMCTL, ["start", REVERT]), stop()]
}

pub(crate) fn stop() -> Command {
    Command::new(SYSTEMCTL, ["stop", TIMER])
}

/// Returns the command that installs the boot entry of `system`, which the profile must name
/// already, and ends once it is there.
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

pub(crate) fn reboot() -> Command {
    Command::new(SYSTEMCTL, ["reboot"])
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use locket::schema::test::path;

    use super::*;

    #[test]
    fn an_activation_ends_before_the_rollback_starts() {
        let period = ConfirmTimeout(Duration::from_secs(600));
        let has = |command: Command, word: &str| command.arguments.iter().any(|arg| arg == word);
        assert!(has(trial(period), "--on-active=600"));
        assert!(has(
            switch(&path("new"), period),
            "--property=RuntimeMaxSec=540"
        ));
    }
}
