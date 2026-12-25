//! How a NixOS host switches to a system, as a pure function of what is found of the host. A system
//! that changes Linux or a filesystem is tried by a reboot, and any other in place. The host
//! commits to it once another host of the locket has answered while it runs, and reverts it if none
//! does.

use std::collections::BTreeMap;
use std::ops::Not;
use std::str::FromStr;
use std::time::Duration;

use host::Unit;
use host::{Error, Need};
use locket::schema::nix::{StorePath, Systems};
use serde::Serialize;

pub(crate) const ROLLBACK: &str = "locket-rollback";

pub(crate) const SWITCH: &str = "locket-switch";

pub(crate) const TIMER: &str = "locket-rollback.timer";

/// Activates the system that the profile names, once [`TIMER`] elapses.
pub(crate) const REVERT: &str = "locket-rollback.service";

pub(crate) const ACTIVATION: &str = "locket-switch.service";

/// Holds back `boot-complete.target`, after which systemd marks a boot as good, until the file
/// [`CONFIRMED`] is there. systemd-boot counts each entry for one boot: where the file does not
/// come, this service restarts the host, which then boots the entry before.
pub(crate) const CHECK: &str = "locket-boot-check.service";

pub(crate) const RUN: &str = "/run/locket";

/// The file in [`RUN`] that confirms this boot.
pub(crate) const CONFIRMED: &str = "confirmed";

/// The file in [`RUN`] that says that the host began its trial in this boot.
pub(crate) const TRIED: &str = "tried";

pub(crate) const STATE: &str = "/state";

/// The file in [`STATE`] that names the system that the host last committed to. Its entry is
/// counted too, and first booted whenever the host restarts, which may be while every other host is
/// away: so that boot is confirmed at once.
pub(crate) const KEPT: &str = "kept";

/// The setting that is the [`ConfirmTimeout`], in seconds: also the longest that [`CHECK`] waits.
pub(crate) const CONFIRM_TIMEOUT: &str = "confirm-timeout";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConfirmTimeout(pub(crate) Duration);

impl FromStr for ConfirmTimeout {
    type Err = std::num::ParseIntError;

    fn from_str(s: &str) -> Result<ConfirmTimeout, Self::Err> {
        s.trim()
            .parse()
            .map(|seconds| ConfirmTimeout(Duration::from_secs(seconds)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Boot {
    /// It is confirmed, or needs no confirmation.
    Confirmed,
    /// It awaits its confirmation, and runs the system that the host last committed to.
    Kept,
    /// It awaits its confirmation, and another host must answer first.
    Tried,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Host {
    #[serde(flatten)]
    pub(crate) systems: Systems,
    /// Whether the system that runs has another version of this component, which takes over once it
    /// starts.
    pub(crate) replaced: bool,
    /// Whether the host has rebooted since it began the trial.
    #[serde(skip_serializing_if = "Not::not")]
    pub(crate) rebooted: bool,
    #[serde(skip_serializing_if = "Not::not")]
    pub(crate) reverts: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) activation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) revert: Option<String>,
}

impl Host {
    /// Returns a host that has switched to `system`.
    pub(crate) fn of(system: &StorePath) -> Host {
        Host {
            systems: Systems::of(system),
            replaced: false,
            rebooted: false,
            reverts: false,
            activation: None,
            revert: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Act {
    Reach,
    /// Waits until the version of this component that the system that runs has takes over, or that system is
    /// reverted.
    Await,
    Confirm,
    Stop,
    Reset(Vec<&'static str>),
    Restore(StorePath),
    /// Tries the declared system: in place, or by a reboot if it changes Linux or a filesystem.
    Try(Need),
    Activate(StorePath),
    Reboot(StorePath),
    /// Has the host boot the declared system, which runs, from now on. The trial is recorded until then.
    Commit(Need),
    End,
    GiveUp(String, Undo),
}

/// What undoes a trial that is given up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Undo {
    Nothing,
    Revert,
    /// The profile and the boot entry of this system, which the host runs.
    Install(StorePath),
}

const UNCONFIRMED: &str = "switch not confirmed before the timeout; reverted";

/// Returns the steps that switch the host to the system that `need` names: none if it runs and
/// boots that, and tries nothing.
pub(crate) fn steps(need: &Need, found: &Host) -> Vec<Act> {
    let target = &need.system.path;
    let Systems {
        runs,
        boots,
        tries,
        began,
        ..
    } = &found.systems;
    let (running, booting) = (runs == target, boots == target);
    let stop = || found.reverts.then_some(Act::Stop);
    let reset = || {
        let units = [(ACTIVATION, &found.activation), (REVERT, &found.revert)];
        let failed = units.into_iter().filter(|(_, failure)| failure.is_some());
        let failed: Vec<&str> = failed.map(|(unit, _)| unit).collect();
        (!failed.is_empty()).then_some(Act::Reset(failed))
    };
    // The timer is stopped once a host has answered, and a timer that has elapsed does not stop.
    // A system commits itself: one whose own version of this component does not start is reverted.
    let commit = || {
        if found.replaced {
            return vec![Act::Await];
        }
        let reached = [Act::Reach].into_iter().chain(stop()).chain(reset());
        reached.chain([Act::Commit(need.clone())]).collect()
    };
    if tries.as_ref() == Some(target) {
        match tried(target, found, running, booting) {
            None => return commit(),
            // It ended for the declaration that began it. A newer one tries the system afresh.
            Some(Act::GiveUp(..)) if !running && *began < Some(need.serial) => {}
            Some(act) => return vec![act],
        }
    }
    let rest = match (running, booting) {
        (true, true) if tries.is_some() => vec![Act::End],
        (true, true) => vec![],
        (true, false) => return commit(),
        (false, _) => {
            // The profile names the system to revert to, unless a reboot into another was tried.
            let restores = boots != runs && tries.as_ref() != Some(runs);
            let restore = restores.then(|| Act::Restore(runs.clone()));
            let steps = restore.into_iter().chain(reset());
            steps.chain([Act::Try(need.clone())]).collect()
        }
    };
    stop().into_iter().chain(rest).collect()
}

/// Returns the step that continues or ends the trial of `target`, or `None` where the host runs it,
/// so that it is committed to.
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
        (false, _) if found.rebooted => give_up(format!(
            "host restarted while it switched, and runs `{}` until the next deploy",
            found.systems.runs
        )),
        (false, true) => Some(Act::Reboot(target.clone())),
        (false, false) if found.reverts => Some(Act::Activate(target.clone())),
        (false, false) => give_up(UNCONFIRMED.to_owned()),
    }
}

/// Returns the state of each unit in `shown`, by name, as [`show`](crate::command::show) prints
/// them.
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
    use locket::schema::declaration::{Declaration, System};
    use locket::schema::test::path;

    use super::*;

    fn host(runs: &str, boots: &str, tries: Option<&str>) -> Host {
        Host {
            systems: Systems {
                runs: path(runs),
                boots: path(boots),
                tries: tries.map(path),
                began: tries.map(|_| 1),
                refused: None,
            },
            ..Host::of(&path(runs))
        }
    }

    #[test]
    fn a_switch_that_was_interrupted_goes_on_from_what_the_host_is_found_to_run() {
        let need = Need {
            system: System {
                path: path("new"),
                derivation: path("new.drv"),
            },
            resource: "system guest".to_owned(),
            own: false,
            builder: Declaration::default().builder,
            serial: 1,
        };
        let armed = |runs, boots, tries| Host {
            reverts: true,
            ..host(runs, boots, tries)
        };
        let replaced = Host {
            replaced: true,
            ..armed("new", "old", Some("new"))
        };
        let stuck = Host {
            revert: Some("timeout".to_owned()),
            ..host("new", "old", Some("new"))
        };
        let booted = Host {
            rebooted: true,
            ..host("new", "new", Some("new"))
        };
        let (again, commit) = (Act::Try(need.clone()), Act::Commit(need.clone()));
        let why = "revert failed: timeout".to_owned();
        let gone = format!(
            "host restarted while it switched, and runs `{}` until the next deploy",
            path("old")
        );
        for (found, expected) in [
            // In place: before the activation, after it, and once the system is installed.
            (
                armed("old", "old", Some("new")),
                vec![Act::Activate(path("new"))],
            ),
            (
                armed("new", "old", Some("new")),
                vec![Act::Reach, Act::Stop, commit.clone()],
            ),
            (
                host("new", "new", Some("new")),
                vec![Act::Reach, commit.clone()],
            ),
            (replaced, vec![Act::Await]),
            (stuck, vec![Act::GiveUp(why, Undo::Nothing)]),
            // By a reboot: before it, and after its boot is confirmed.
            (
                host("old", "new", Some("new")),
                vec![Act::Reboot(path("new"))],
            ),
            (booted, vec![Act::End]),
            // The power went as the system was installed: the profile names it, and its entry is missing.
            (
                Host {
                    rebooted: true,
                    ..host("old", "new", Some("new"))
                },
                vec![Act::GiveUp(gone, Undo::Install(path("old")))],
            ),
            // The trial of another system: the profile names the one to revert to.
            (
                armed("tried", "old", Some("tried")),
                vec![Act::Stop, again.clone()],
            ),
            (
                host("old", "tried", Some("tried")),
                vec![Act::Restore(path("old")), again],
            ),
            (host("new", "new", Some("tried")), vec![Act::End]),
            // A person activated the declared system, after a trial of it that failed.
            (
                Host {
                    activation: Some("exit-code".to_owned()),
                    ..host("new", "old", None)
                },
                vec![Act::Reach, Act::Reset(vec![ACTIVATION]), commit],
            ),
        ] {
            assert_eq!(steps(&need, &found), expected, "{found:?}");
        }
        // A newer declaration goes on with a trial, and tries afresh a system whose trial has ended.
        let newer = Need { serial: 2, ..need };
        let again = Act::Try(newer.clone());
        let restarted = Host {
            rebooted: true,
            ..host("old", "new", Some("new"))
        };
        let failed = Host {
            activation: Some("exit-code".to_owned()),
            ..armed("new", "old", Some("new"))
        };
        let why = "activation failed: exit-code".to_owned();
        for (found, expected) in [
            (
                armed("old", "old", Some("new")),
                vec![Act::Activate(path("new"))],
            ),
            (restarted, vec![Act::Restore(path("old")), again.clone()]),
            (host("old", "old", Some("new")), vec![again]),
            // It runs what failed, and first goes back.
            (failed, vec![Act::GiveUp(why, Undo::Revert)]),
        ] {
            assert_eq!(steps(&newer, &found), expected, "{found:?}");
        }
    }
}
