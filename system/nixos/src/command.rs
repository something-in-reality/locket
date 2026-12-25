//! The commands of a switch. A system is activated by its own `switch-to-configuration`, in a
//! transient unit of `systemd-run` as `nixos-rebuild` does it, so an activation survives the kernel
//! that it restarts, and what it writes is in its file in [`LOGS`]. One activation of a host runs at a time,
//! whoever started it, and the unit of each waits for the one before.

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

/// The file that `switch-to-configuration` locks while it runs. It fails at once where another has the lock.
const LOCK: &str = "/run/nixos/switch-to-configuration.lock";

/// Returns the command that runs `words` in a transient unit with `options`, once no activation has the
/// [`LOCK`]. It waits with the programs of `system`, a toplevel or a link to one.
fn transient(options: &[&str], system: &str, words: &[&str]) -> Command {
    let programs = format!("{system}/sw/bin");
    let wait = format!("--property=ExecStartPre=-{programs}/flock {LOCK} {programs}/true");
    let own = [
        "--service-type=exec",
        "--quiet",
        "--property=TimeoutStartSec=infinity",
        &wait,
    ];
    Command::new(SYSTEMD_RUN, [&own, options, words].concat())
}

/// Returns the command that does `action`, such as `test`, with the `switch-to-configuration` of `system`,
/// in a transient unit with `options`.
fn activation(options: &[&str], system: &str, action: &str) -> Command {
    let switch = format!("{system}/bin/switch-to-configuration");
    transient(options, system, &[&switch, action])
}

/// Returns the command that ends once no activation runs.
pub(crate) fn wait() -> Command {
    transient(&["--wait", "--collect"], CURRENT, &["true"])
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
    let timer = [
        unit.as_str(),
        &after,
        "--timer-property=RemainAfterElapse=no",
    ];
    activation(&[&timer, Checks::Skip.options()].concat(), PROFILE, "test")
}

/// Returns the command that starts the activation of `system`, under the rollback that starts after `period`.
/// The rollback waits for the activation to end, so systemd ends one that still runs after nine tenths of that.
pub(crate) fn switch(system: &StorePath, period: ConfirmTimeout) -> Command {
    let file = format!("{LOGS}/{}", log(SWITCH));
    let options = [
        format!("--unit={SWITCH}"),
        format!("--property=RuntimeMaxSec={}", (period.0 * 9 / 10).as_secs()),
        format!("--property=StandardOutput=truncate:{file}"),
        format!("--property=StandardError=truncate:{file}"),
    ];
    activation(
        &options.each_ref().map(String::as_str),
        system.as_str(),
        "test",
    )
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
    let unit = format!("--unit={BOOT}");
    let options = [unit.as_str(), "--wait", "--pipe", "--collect"];
    activation(
        &[&options, checks.options()].concat(),
        system.as_str(),
        "boot",
    )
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

    #[test]
    fn whatever_activates_a_system_waits_until_no_other_activation_runs() {
        let (new, period) = (path("new"), ConfirmTimeout(Duration::from_secs(600)));
        for (command, system) in [
            (wait(), CURRENT),
            (trial(period), PROFILE),
            (switch(&new, period), new.as_str()),
            (boot(&new, Checks::Run), new.as_str()),
        ] {
            let bin = format!("{system}/sw/bin");
            let flock = format!("--property=ExecStartPre=-{bin}/flock {LOCK} {bin}/true");
            for word in [flock.as_str(), "--property=TimeoutStartSec=infinity"] {
                let has = command.arguments.iter().any(|argument| argument == word);
                assert!(has, "{word}: {command:?}");
            }
        }
    }
}
