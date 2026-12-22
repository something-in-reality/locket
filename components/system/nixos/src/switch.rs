//! How a NixOS host switches to a system, as a pure function of what is found of the host
//! ([`steps`]).
//!
//! A system is tried, committed to once another host of the locket has answered this one while it
//! runs the system ([`answered`](locket::answered)), and reverted if none does. So a system that
//! cuts the host off is not kept, and whether the database can be reached decides nothing. A
//! system that changes Linux or a filesystem is tried by rebooting into it, and
//! systemd-boot's boot counting reverts it: each entry the profile installs is counted for one boot.
//! Any other is tried in place, and a transient timer reverts it.
//!
//! - In place: the timer [`TIMER`] is started, whose service [`REVERT`] activates the system that the
//!   profile names after the [`ConfirmTimeout`]. The system is activated with `switch-to-configuration
//!   test` in the transient unit [`ACTIVATION`], which keeps running if the kernel restarts. Once the
//!   host runs it, the timer is stopped, the profile set and the boot entry installed.
//! - By reboot: the profile is set, the counted boot entry installed, and the host rebooted. A boot
//!   that is not confirmed falls back, and the profile is then set back to the system that runs.
//!
//! The host says itself which system it tries ([`begin`](system::host::begin)), until it has
//! committed to it or given it up. The file [`TRIED`] in [`RUN`], which holds files for the current
//! boot only, says that the trial began in this boot. A trial that ended without the host running the
//! system is given up, which refuses the system until a newer declaration.
//!
//! A counted boot is confirmed as a thing of its own, whichever system the host booted: once another
//! host has answered, the file [`CONFIRMED`] is written in [`RUN`]. `locket-boot-check.service` alone
//! decides whether the boot is kept. It waits for the file before `boot-complete.target`, after which
//! systemd marks the boot as good. If the file does not come, the check fails, the host reboots, and
//! systemd-boot falls back to the previous entry.
//!
//! The entry of a system that was switched to in place is counted too, and is first booted whenever the
//! host next restarts. The file [`KEPT`] names the system that the host last committed to, whose boot is
//! confirmed at once, so that a restart while every other host is away does not revert it.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::time::Duration;

use locket::schema::nix::{StorePath, Systems};
use serde::{Deserialize, Serialize};
use system::host::Unit;
use system::{Error, Need};

/// The transient unit of the rollback: its timer, and the service the timer starts to revert.
pub(crate) const ROLLBACK: &str = "locket-rollback";

/// The transient unit that activates the system under the rollback.
pub(crate) const SWITCH: &str = "locket-switch";

/// The rollback's timer.
pub(crate) const TIMER: &str = "locket-rollback.timer";

/// The rollback's service, which activates the system the profile names.
pub(crate) const REVERT: &str = "locket-rollback.service";

/// The service that activates the system under the rollback.
pub(crate) const ACTIVATION: &str = "locket-switch.service";

/// The directory of the kernel's files for the current boot, which the host's module creates.
pub(crate) const RUN: &str = "/run/locket";

/// The file in [`RUN`] whose existence confirms the current boot; `locket-boot-check.service`
/// waits for it.
pub(crate) const CONFIRMED: &str = "confirmed";

/// The file in [`RUN`] whose existence says that the host began its trial in this boot.
pub(crate) const TRIED: &str = "tried";

/// The component's own directory.
pub(crate) const STATE: &str = "/state";

/// The file in [`STATE`] that names the system the host last committed to.
pub(crate) const KEPT: &str = "kept";

/// The setting that contains the [`ConfirmTimeout`], in seconds. The host's module uses it as the
/// maximum time `locket-boot-check.service` waits for a counted boot to be confirmed.
pub(crate) const CONFIRM_TIMEOUT: &str = "confirm-timeout";

/// How long a switch, in place or by reboot, waits for another host to answer before it reverts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConfirmTimeout(pub(crate) Duration);

impl FromStr for ConfirmTimeout {
    type Err = std::num::ParseIntError;

    /// Parses a whole number of seconds.
    fn from_str(s: &str) -> Result<ConfirmTimeout, Self::Err> {
        s.trim()
            .parse()
            .map(|seconds| ConfirmTimeout(Duration::from_secs(seconds)))
    }
}

/// Returns whether `status`, the output of `systemd-bless-boot status`, says that the host's boot is
/// counted, and marked neither good nor bad yet. systemd calls such a boot `dirty` where its entry has no
/// try left, as in each boot of an entry that is counted for one.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for a status that systemd does not have.
pub(crate) fn counted(status: &str) -> Result<bool, Error> {
    match status.trim() {
        "indeterminate" | "dirty" => Ok(true),
        "clean" | "good" | "bad" => Ok(false),
        other => Err(Error::Invalid {
            what: "boot assessment",
            value: other.to_owned(),
        }),
    }
}

/// What is found of the host's boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Boot {
    /// It is confirmed, or needs no confirmation.
    Confirmed,
    /// It awaits its confirmation, and runs the system that the host last committed to.
    Kept,
    /// It awaits its confirmation, and another host must answer first.
    Tried,
}

/// What is found of the host's systems, while no unit changes them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Host {
    /// The systems that the host runs, boots and tries.
    #[serde(flatten)]
    pub(crate) systems: Systems,
    /// Whether the host has rebooted since it began the trial.
    pub(crate) rebooted: bool,
    /// Whether the rollback's timer is set.
    pub(crate) reverts: bool,
    /// Why the activation failed, if its last run did.
    pub(crate) activation: Option<String>,
    /// Why the revert failed, if its last run did.
    pub(crate) revert: Option<String>,
}

/// A step of a switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Act {
    /// Waits until another host has answered this one.
    Reach,
    /// Writes the file [`CONFIRMED`].
    Confirm,
    /// Stops the rollback's timer.
    Stop,
    /// Resets the failed state of these units.
    Reset(Vec<&'static str>),
    /// Sets the profile to the system that the host runs, and installs its boot entry.
    Restore(StorePath),
    /// Tries the declared system: in place, or by a reboot if it changes Linux or a filesystem.
    Try(Need),
    /// Activates the system under the rollback, whose timer is set.
    Activate(StorePath),
    /// Sets the profile to the system, installs its boot entry and reboots.
    Reboot(StorePath),
    /// Sets the profile to the system that runs, installs its boot entry, and ends the trial.
    Commit(StorePath),
    /// Ends the trial of a system that the host has committed to, or no longer tries.
    End,
    /// Gives up the trial, for this reason, after undoing what it did.
    GiveUp(String, Undo),
}

/// What undoes a trial that is given up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Undo {
    /// Nothing: the host has reverted.
    Nothing,
    /// The rollback's service, which the timer would start.
    Revert,
    /// Setting the profile back to this system, which the host runs, and installing its boot entry.
    Install(StorePath),
    /// The same, and activating the system.
    Activate(StorePath),
}

/// Why a trial ended without the host running the system, as no other host answered it.
const UNCONFIRMED: &str = "switch not confirmed before the timeout; reverted";

/// Returns the steps that switch the host to the system that `need` names, given what is `found`. There
/// are none if the host runs and boots it, and tries nothing.
pub(crate) fn steps(need: &Need, found: &Host) -> Vec<Act> {
    let target = &need.system.path;
    let Systems {
        runs, boots, tries, ..
    } = &found.systems;
    let (running, booting) = (runs == target, boots == target);
    let stop = || found.reverts.then_some(Act::Stop);
    // The timer is stopped once a host has answered, and a timer that has elapsed does not stop.
    let commit = || {
        let reached = [Act::Reach].into_iter().chain(stop());
        reached.chain([Act::Commit(target.clone())]).collect()
    };
    let rest = match (running, booting) {
        _ if tries.as_ref() == Some(target) => {
            return match tried(target, found, running, booting) {
                Some(act) => vec![act],
                None => commit(),
            };
        }
        (true, true) if tries.is_some() => vec![Act::End],
        (true, true) => vec![],
        (true, false) => return commit(),
        (false, _) => {
            // The profile names the system to revert to, unless a reboot into another was tried.
            let restores = boots != runs && tries.as_ref() != Some(runs);
            let restore = restores.then(|| Act::Restore(runs.clone()));
            let units = [(ACTIVATION, &found.activation), (REVERT, &found.revert)];
            let failed = units.into_iter().filter(|(_, failure)| failure.is_some());
            let failed: Vec<&str> = failed.map(|(unit, _)| unit).collect();
            let reset = (!failed.is_empty()).then_some(Act::Reset(failed));
            let steps = restore.into_iter().chain(reset);
            steps.chain([Act::Try(need.clone())]).collect()
        }
    };
    stop().into_iter().chain(rest).collect()
}

/// Returns the step that continues or ends the trial of `target`, or `None` where the host runs it, so
/// that it is committed to.
fn tried(target: &StorePath, found: &Host, running: bool, booting: bool) -> Option<Act> {
    let undo = match found {
        Host { rebooted: true, .. } => Undo::Install(found.systems.runs.clone()),
        Host { reverts: true, .. } => Undo::Revert,
        _ => Undo::Nothing,
    };
    let give_up = |why: String| Some(Act::GiveUp(why, undo));
    if let Some(why) = &found.revert {
        return give_up(format!("revert failed: {why}"));
    }
    if let Some(why) = &found.activation {
        return give_up(Error::Activation(why.clone()).to_string());
    }
    match (running, booting) {
        (true, true) if found.rebooted => Some(Act::End),
        (true, _) => None,
        (false, _) if found.rebooted => {
            give_up(Error::Runs(found.systems.runs.clone()).to_string())
        }
        (false, true) => Some(Act::Reboot(target.clone())),
        (false, false) if found.reverts => Some(Act::Activate(target.clone())),
        (false, false) => give_up(UNCONFIRMED.to_owned()),
    }
}

/// Returns the state of each unit described in `shown`, the output of
/// `systemctl show --property=Id,ActiveState,Result`, keyed by name. A failed unit carries
/// systemd's result, such as `exit-code`, `signal` or `timeout`.
pub(crate) fn units(shown: &str) -> BTreeMap<String, Unit> {
    let shown = shown.split("\n\n").filter_map(|block| {
        let property = |name: &str| {
            block
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
        };
        let id = property("Id")?;
        let unit = match property("ActiveState").unwrap_or_default() {
            "active" | "activating" | "deactivating" | "reloading" | "refreshing" => Unit::Active,
            "failed" => Unit::Failed(property("Result").unwrap_or_default().to_owned()),
            _ => Unit::Inactive,
        };
        Some((id.to_owned(), unit))
    });
    shown.collect()
}

#[cfg(test)]
mod tests {
    use locket::schema::declaration::System;
    use locket::schema::test::{declaration, path};

    use super::*;

    /// Returns a host that runs `runs`, boots `boots` and tries `tries`, in this boot.
    fn host(runs: &str, boots: &str, tries: Option<&str>) -> Host {
        Host {
            systems: Systems {
                runs: path(runs),
                boots: path(boots),
                tries: tries.map(path),
                refused: None,
            },
            rebooted: false,
            reverts: false,
            activation: None,
            revert: None,
        }
    }

    /// Returns the need of the system `new`.
    fn new() -> Need {
        Need {
            system: System {
                path: path("new"),
                derivation: path("new.drv"),
            },
            thing: "system guest".to_owned(),
            own: false,
            builder: declaration().builder,
            serial: 1,
        }
    }

    /// Returns the steps toward `new`.
    fn toward_new(found: &Host) -> Vec<Act> {
        steps(&new(), found)
    }

    /// Returns the step that gives up for `why`, and undoes the trial with `undo`.
    fn give_up(why: &str, undo: Undo) -> Vec<Act> {
        vec![Act::GiveUp(why.to_owned(), undo)]
    }

    #[test]
    fn a_host_tries_a_system_and_commits_to_it_once_it_runs_it() {
        assert_eq!(toward_new(&host("old", "old", None)), [Act::Try(new())]);
        let armed = Host {
            reverts: true,
            ..host("old", "old", Some("new"))
        };
        assert_eq!(toward_new(&armed), [Act::Activate(path("new"))]);
        let running = Host {
            reverts: true,
            ..host("new", "old", Some("new"))
        };
        let commit = [Act::Reach, Act::Stop, Act::Commit(path("new"))];
        assert_eq!(toward_new(&running), commit);
        let set = host("new", "new", Some("new"));
        assert_eq!(toward_new(&set), [Act::Reach, Act::Commit(path("new"))]);
        assert_eq!(toward_new(&host("new", "new", None)), []);
    }

    #[test]
    fn a_trial_that_failed_or_was_not_confirmed_is_given_up() {
        let failed = Host {
            reverts: true,
            activation: Some("exit-code".to_owned()),
            ..host("new", "old", Some("new"))
        };
        let why = "activation failed: exit-code";
        assert_eq!(toward_new(&failed), give_up(why, Undo::Revert));
        let reverted = host("old", "old", Some("new"));
        assert_eq!(toward_new(&reverted), give_up(UNCONFIRMED, Undo::Nothing));
        let stuck = Host {
            revert: Some("timeout".to_owned()),
            ..host("new", "old", Some("new"))
        };
        let why = "revert failed: timeout";
        assert_eq!(toward_new(&stuck), give_up(why, Undo::Nothing));
    }

    #[test]
    fn a_reboot_that_did_not_happen_is_made_again_and_one_that_fell_back_is_given_up() {
        let set = host("old", "new", Some("new"));
        assert_eq!(toward_new(&set), [Act::Reboot(path("new"))]);
        let fallen = Host {
            rebooted: true,
            ..set
        };
        let why = Error::Runs(path("old")).to_string();
        assert_eq!(
            toward_new(&fallen),
            give_up(&why, Undo::Install(path("old")))
        );
        let booted = Host {
            rebooted: true,
            ..host("new", "new", Some("new"))
        };
        assert_eq!(toward_new(&booted), [Act::End]);
    }

    // The profile names the system to revert to, so a system that only a trial installed is not left
    // there, and one that only a trial runs is not put there.
    #[test]
    fn a_newer_declaration_replaces_a_trial_and_keeps_the_system_to_revert_to() {
        let in_place = Host {
            reverts: true,
            ..host("tried", "old", Some("tried"))
        };
        assert_eq!(toward_new(&in_place), [Act::Stop, Act::Try(new())]);
        let by_reboot = host("old", "tried", Some("tried"));
        let restored = [Act::Restore(path("old")), Act::Try(new())];
        assert_eq!(toward_new(&by_reboot), restored);
        let back = host("new", "new", Some("tried"));
        assert_eq!(toward_new(&back), [Act::End]);
    }

    #[test]
    fn a_host_that_runs_a_system_it_does_not_boot_commits_to_it() {
        let uninstalled = Host {
            reverts: true,
            ..host("new", "old", None)
        };
        let expected = [Act::Reach, Act::Stop, Act::Commit(path("new"))];
        assert_eq!(toward_new(&uninstalled), expected);
    }

    #[test]
    fn a_failed_unit_is_reset_before_the_next_trial() {
        let failed = Host {
            activation: Some("exit-code".to_owned()),
            ..host("old", "old", None)
        };
        let reset = Act::Reset(vec![ACTIVATION]);
        assert_eq!(toward_new(&failed), [reset, Act::Try(new())]);
    }

    #[test]
    fn units_are_read_from_systemctl() {
        let shown = "Id=locket-rollback.timer\nActiveState=active\nResult=success\n\n\
                     Id=locket-switch.service\nActiveState=failed\nResult=exit-code\n\n\
                     Id=locket-rollback.service\nActiveState=inactive\nResult=success\n";
        let expected = [
            (TIMER.to_owned(), Unit::Active),
            (ACTIVATION.to_owned(), Unit::Failed("exit-code".to_owned())),
            (REVERT.to_owned(), Unit::Inactive),
        ];
        assert_eq!(units(shown), expected.into());
    }

    #[test]
    fn only_a_counted_boot_that_is_not_marked_awaits_confirmation() {
        let counted = |status| counted(status).ok();
        for status in ["indeterminate\n", "dirty\n"] {
            assert_eq!(counted(status), Some(true), "{status}");
        }
        for status in ["clean", "good", "bad"] {
            assert_eq!(counted(status), Some(false), "{status}");
        }
        assert_eq!(counted("unknown"), None);
    }
}
