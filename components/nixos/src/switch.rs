//! What a NixOS host does next toward a system: a pure function of the stage of the host's switch
//! to it and of what is observed of the host.
//!
//! A switch is tried under systemd's own units, and reverts itself unless it is confirmed:
//!
//! 1. `Substituting`: the system and its closure are substituted from the cache. A system that
//!    changes the kernel or a filesystem ([`reboots`](Observed::reboots)) is booted into:
//!    `Rebooting` is published with the boot id the host reboots from, the profile set, the boot
//!    entry installed, and the host rebooted. Back under the same boot id, the reboot has not
//!    happened and is done again; under another, the host either runs the system, or its boot
//!    fell back, which is the switch's failure and is not booted again. Any other system is
//!    tried: the transient timer [`TIMER`] is started, whose service [`REVERT`] activates the
//!    system the profile names after [`PERIOD`], and `Switching` is published.
//! 2. `Switching`: the system is activated with `switch-to-configuration test` in the transient
//!    unit [`ACTIVATION`], which a restart of the kernel leaves running. An activation that fails
//!    is reverted at once. Once the host runs the system, `Confirming` is published; the log's
//!    acknowledgement of it shows that the host, running the system, reaches the store hosts.
//! 3. `Confirming`: the trial's timer is stopped, the profile set, the boot entry installed, and
//!    the switch's success published.
//!
//! The profile is set only once a switch is confirmed or booted into, so a trial that ends
//! unconfirmed, by its timer or by a reboot, leaves the host running the system the profile names,
//! and the switch's failure is published. Each step is taken from what is observed, so a component
//! restarted at any step resumes there. A switch begins as [`system::begin`] states: a host that
//! runs the system with no switch to it publishes that it runs it.

use std::collections::BTreeMap;
use std::time::Duration;

use locket::schema::nix::{Stage, StorePath};
use nix_store::system;

/// The transient unit of a trial: its timer, and the service the timer starts, which reverts.
pub const TRIAL: &str = "locket-trial";

/// The transient unit that activates the system on trial.
pub const SWITCH: &str = "locket-switch";

/// The trial's timer.
pub const TIMER: &str = "locket-trial.timer";

/// The trial's service, which activates the system the profile names.
pub const REVERT: &str = "locket-trial.service";

/// The service that activates the system on trial.
pub const ACTIVATION: &str = "locket-switch.service";

/// How long a trial waits for its confirmation before it reverts.
pub const PERIOD: Duration = Duration::from_mins(10);

/// The state of a systemd unit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Unit {
    /// Not running: inactive, or not loaded.
    #[default]
    Inactive,
    /// Running, starting or stopping; a timer waiting to elapse.
    Active,
    /// Failed, with why: the last lines it wrote, or systemd's result.
    Failed(String),
}

/// A unit as `systemctl show` describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shown {
    /// Its state, with systemd's result where it failed: `exit-code`, `signal`, `timeout`.
    pub unit: Unit,
    /// The id of its newest invocation, which its lines in the journal carry.
    pub invocation: Option<String>,
}

/// What a round observes of the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// The system the host runs.
    pub current: StorePath,
    /// The system the profile names, which the host boots.
    pub profile: StorePath,
    /// The boot the host runs: Linux's `/proc/sys/kernel/random/boot_id`.
    pub boot_id: String,
    /// Whether the store holds the system switched to and its closure, as substituted this round.
    pub substituted: bool,
    /// Whether the system switched to boots another kernel, initrd or command line than the one
    /// the host runs, or drops or changes a mount of it.
    pub reboots: bool,
    /// The trial's timer.
    pub timer: Unit,
    /// The trial's service, which reverts.
    pub revert: Unit,
    /// The service that activates the system on trial.
    pub activation: Unit,
}

/// What a round does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing, until the next declaration.
    Wait,
    /// Nothing yet: a unit is changing the host, which the round observes again after a pause.
    Poll,
    /// Publishes the switch at this stage.
    Publish(Stage),
    /// Substitutes the system and its closure from the cache.
    Substitute,
    /// Resets these units, which an earlier switch left failed.
    Reset(Vec<&'static str>),
    /// Starts the trial's timer.
    Try,
    /// Activates the system in [`ACTIVATION`].
    Activate,
    /// Reverts now: starts the trial's service and stops its timer.
    Revert,
    /// Stops the trial's timer, so the trial no longer reverts.
    Stop,
    /// Sets the profile to the system and installs its boot entry, then publishes the switch's
    /// success; where either fails, sets the profile back to `previous` and activates it.
    Commit {
        /// The system the profile names.
        previous: StorePath,
    },
    /// Sets the profile to the system, installs its boot entry and reboots; where any fails,
    /// sets the profile back to `previous`.
    Boot {
        /// The system the profile names.
        previous: StorePath,
    },
}

/// Returns what the host does next toward `target`, given the stage of its switch to it, `None`
/// where none has begun, and what is observed of the host.
pub fn next(target: &StorePath, stage: Option<&Stage>, observed: &Observed) -> Step {
    let changing = [&observed.activation, &observed.revert].contains(&&Unit::Active);
    let running = observed.current == *target;
    match stage {
        Some(Stage::Done(_)) => Step::Wait,
        _ if changing => Step::Poll,
        None => Step::Publish(system::begin(target, &observed.current)),
        Some(Stage::Substituting) => substituting(observed),
        Some(Stage::Switching) => switching(observed, running),
        Some(Stage::Rebooting { boot_id }) => rebooting(target, observed, running, boot_id),
        Some(Stage::Confirming) => confirming(observed, running),
    }
}

/// Returns the step of a switch whose system is being substituted.
fn substituting(observed: &Observed) -> Step {
    let units = [
        (ACTIVATION, &observed.activation),
        (REVERT, &observed.revert),
    ];
    let failed: Vec<&'static str> = units
        .into_iter()
        .filter(|(_, unit)| matches!(unit, Unit::Failed(_)))
        .map(|(name, _)| name)
        .collect();
    if !observed.substituted {
        Step::Substitute
    } else if !failed.is_empty() {
        Step::Reset(failed)
    } else if observed.reboots {
        Step::Publish(Stage::Rebooting {
            boot_id: observed.boot_id.clone(),
        })
    } else if observed.timer == Unit::Active {
        Step::Publish(Stage::Switching)
    } else {
        Step::Try
    }
}

/// Returns the step of a switch whose system the host reboots into from the boot `boot_id`.
fn rebooting(target: &StorePath, observed: &Observed, running: bool, boot_id: &str) -> Step {
    if running && observed.profile == *target {
        done(Ok(()))
    } else if observed.boot_id == boot_id {
        Step::Boot {
            previous: observed.profile.clone(),
        }
    } else {
        done(Err(format!("boot fell back to `{}`", observed.current)))
    }
}

/// Returns the step of a switch whose system is being activated on trial.
fn switching(observed: &Observed, running: bool) -> Step {
    let trial = observed.timer == Unit::Active;
    if let Unit::Failed(why) = &observed.activation {
        return if trial {
            Step::Revert
        } else {
            failed(format!("activation failed: {why}"), &observed.revert)
        };
    }
    if let Unit::Failed(why) = &observed.revert {
        return done(Err(format!("revert failed: {why}")));
    }
    match (trial, running) {
        (true, true) => Step::Publish(Stage::Confirming),
        (true, false) => Step::Activate,
        (false, _) => done(Err(unconfirmed(running))),
    }
}

/// Returns the step of a switch the log has acknowledged the host running.
fn confirming(observed: &Observed, running: bool) -> Step {
    if let Unit::Failed(why) = &observed.revert {
        return done(Err(format!("revert failed: {why}")));
    }
    match (observed.timer == Unit::Active, running) {
        (true, true) => Step::Stop,
        (true, false) => Step::Revert,
        (false, true) => Step::Commit {
            previous: observed.profile.clone(),
        },
        (false, false) => done(Err(unconfirmed(running))),
    }
}

/// Returns the step that publishes the switch's outcome.
fn done(outcome: Result<(), String>) -> Step {
    Step::Publish(Stage::Done(outcome))
}

/// Returns the step that publishes the switch's failure `reason`, and the revert's where it
/// failed too.
fn failed(reason: String, revert: &Unit) -> Step {
    match revert {
        Unit::Failed(why) => done(Err(format!("{reason}\nrevert failed: {why}"))),
        Unit::Inactive | Unit::Active => done(Err(reason)),
    }
}

/// Returns why a trial that ended unconfirmed failed, the host `running` the system tried or not.
fn unconfirmed(running: bool) -> String {
    if running {
        "trial ended unconfirmed".to_owned()
    } else {
        format!("not confirmed within {}s; reverted", PERIOD.as_secs())
    }
}

/// Returns each unit `systemctl show --property=Id,ActiveState,Result,InvocationID` describes in
/// `shown`, by its name.
pub fn units(shown: &str) -> BTreeMap<String, Shown> {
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
        let invocation = property("InvocationID").filter(|id| !id.is_empty());
        let invocation = invocation.map(str::to_owned);
        Some((id.to_owned(), Shown { unit, invocation }))
    });
    shown.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEW: &str = "/nix/store/11111111111111111111111111111111-nixos-system-york";
    const OLD: &str = "/nix/store/22222222222222222222222222222222-nixos-system-york";

    fn path(path: &str) -> StorePath {
        StorePath(path.into())
    }

    /// Returns a host that runs and boots `OLD`, has substituted `NEW`, which it reaches in
    /// place, and has every unit inactive.
    fn old() -> Observed {
        Observed {
            current: path(OLD),
            profile: path(OLD),
            boot_id: "1".into(),
            substituted: true,
            reboots: false,
            timer: Unit::Inactive,
            revert: Unit::Inactive,
            activation: Unit::Inactive,
        }
    }

    /// Returns `old` running `NEW` on trial.
    fn on_trial() -> Observed {
        Observed {
            current: path(NEW),
            timer: Unit::Active,
            ..old()
        }
    }

    fn step(stage: Option<Stage>, observed: Observed) -> Step {
        next(&path(NEW), stage.as_ref(), &observed)
    }

    fn failure(reason: &str) -> Step {
        done(Err(reason.into()))
    }

    const UNCONFIRMED: &str = "not confirmed within 600s; reverted";

    #[test]
    fn a_host_begins_a_switch_to_a_system_it_does_not_run_and_publishes_that_it_runs_one_no_switch_is_to()
     {
        assert_eq!(step(None, old()), Step::Publish(Stage::Substituting));
        let running = Observed {
            current: path(NEW),
            ..old()
        };
        assert_eq!(step(None, running), done(Ok(())));
        let reverting = Observed {
            revert: Unit::Active,
            ..old()
        };
        assert_eq!(step(None, reverting), Step::Poll);
    }

    #[test]
    fn a_switch_that_ended_is_not_begun_again() {
        for outcome in [Ok(()), Err("reverted".to_owned())] {
            assert_eq!(step(Some(Stage::Done(outcome.clone())), old()), Step::Wait);
            let changing = Observed {
                activation: Unit::Active,
                ..old()
            };
            assert_eq!(step(Some(Stage::Done(outcome)), changing), Step::Wait);
        }
    }

    #[test]
    fn a_substituted_system_is_tried_once_earlier_failures_are_reset() {
        let substituting = || Some(Stage::Substituting);
        let unsubstituted = Observed {
            substituted: false,
            ..old()
        };
        assert_eq!(step(substituting(), unsubstituted), Step::Substitute);
        let left = Observed {
            activation: Unit::Failed("exit-code".into()),
            revert: Unit::Failed("signal".into()),
            ..old()
        };
        assert_eq!(
            step(substituting(), left),
            Step::Reset(vec![ACTIVATION, REVERT])
        );
        assert_eq!(step(substituting(), old()), Step::Try);
        let started = Observed {
            timer: Unit::Active,
            ..old()
        };
        assert_eq!(
            step(substituting(), started),
            Step::Publish(Stage::Switching)
        );
    }

    #[test]
    fn a_failed_substitution_leaves_the_switch_substituting_and_is_taken_again() {
        let unsubstituted = Observed {
            substituted: false,
            activation: Unit::Failed("exit-code".into()),
            ..old()
        };
        for _ in 0..3 {
            assert_eq!(
                step(Some(Stage::Substituting), unsubstituted.clone()),
                Step::Substitute
            );
        }
    }

    fn rebooting() -> Option<Stage> {
        Some(Stage::Rebooting {
            boot_id: "1".into(),
        })
    }

    #[test]
    fn a_system_that_reboots_is_booted_into_from_the_boot_the_host_runs() {
        let reboots = Observed {
            reboots: true,
            ..old()
        };
        let publish = Step::Publish(Stage::Rebooting {
            boot_id: "1".into(),
        });
        assert_eq!(step(Some(Stage::Substituting), reboots.clone()), publish);
        assert_eq!(
            step(rebooting(), reboots),
            Step::Boot {
                previous: path(OLD)
            }
        );
    }

    #[test]
    fn under_the_same_boot_id_the_reboot_has_not_happened_and_is_done_again() {
        let set = Observed {
            profile: path(NEW),
            reboots: true,
            ..old()
        };
        assert_eq!(
            step(rebooting(), set),
            Step::Boot {
                previous: path(NEW)
            }
        );
    }

    #[test]
    fn under_another_boot_id_the_host_runs_the_system_or_its_boot_fell_back() {
        let booted = Observed {
            current: path(NEW),
            profile: path(NEW),
            boot_id: "2".into(),
            ..old()
        };
        assert_eq!(step(rebooting(), booted), done(Ok(())));
        let fell_back = Observed {
            profile: path(NEW),
            boot_id: "2".into(),
            reboots: true,
            ..old()
        };
        assert_eq!(
            step(rebooting(), fell_back),
            failure(&format!("boot fell back to `{OLD}`"))
        );
    }

    #[test]
    fn a_system_on_trial_is_activated_then_its_confirmation_published() {
        let switching = || Some(Stage::Switching);
        let started = Observed {
            timer: Unit::Active,
            ..old()
        };
        assert_eq!(step(switching(), started.clone()), Step::Activate);
        let activating = Observed {
            activation: Unit::Active,
            ..started
        };
        assert_eq!(step(switching(), activating), Step::Poll);
        assert_eq!(
            step(switching(), on_trial()),
            Step::Publish(Stage::Confirming)
        );
    }

    #[test]
    fn a_failed_activation_reverts_at_once_then_publishes_why() {
        let switching = || Some(Stage::Switching);
        let failed = Observed {
            activation: Unit::Failed("error: unit failed".into()),
            ..on_trial()
        };
        assert_eq!(step(switching(), failed.clone()), Step::Revert);
        let reverting = Observed {
            revert: Unit::Active,
            ..failed.clone()
        };
        assert_eq!(step(switching(), reverting), Step::Poll);
        let reverted = Observed {
            current: path(OLD),
            timer: Unit::Inactive,
            ..failed.clone()
        };
        assert_eq!(
            step(switching(), reverted.clone()),
            failure("activation failed: error: unit failed")
        );
        let unreverted = Observed {
            revert: Unit::Failed("exit-code".into()),
            ..reverted
        };
        assert_eq!(
            step(switching(), unreverted),
            failure("activation failed: error: unit failed\nrevert failed: exit-code")
        );
    }

    #[test]
    fn a_trial_that_ends_unconfirmed_publishes_that_it_reverted() {
        for stage in [Stage::Switching, Stage::Confirming] {
            assert_eq!(
                step(Some(stage.clone()), old()),
                failure(UNCONFIRMED),
                "{stage:?}"
            );
            let unreverted = Observed {
                revert: Unit::Failed("exit-code".into()),
                ..old()
            };
            assert_eq!(
                step(Some(stage.clone()), unreverted),
                failure("revert failed: exit-code"),
                "{stage:?}"
            );
        }
        let stopped = Observed {
            current: path(NEW),
            ..old()
        };
        assert_eq!(
            step(Some(Stage::Switching), stopped),
            failure("trial ended unconfirmed")
        );
    }

    #[test]
    fn a_confirmed_trial_is_stopped_then_committed() {
        let confirming = || Some(Stage::Confirming);
        assert_eq!(step(confirming(), on_trial()), Step::Stop);
        let stopped = Observed {
            timer: Unit::Inactive,
            ..on_trial()
        };
        assert_eq!(
            step(confirming(), stopped),
            Step::Commit {
                previous: path(OLD)
            }
        );
        let elsewhere = Observed {
            current: path(OLD),
            ..on_trial()
        };
        assert_eq!(step(confirming(), elsewhere), Step::Revert);
    }

    #[test]
    fn units_read_from_systemctl_show_by_name() {
        let shown = "Id=locket-trial.timer\nActiveState=active\nResult=success\nInvocationID=\n\n\
                     Id=locket-trial.service\nActiveState=inactive\nResult=success\nInvocationID=\n\n\
                     Id=locket-switch.service\nActiveState=failed\nResult=exit-code\n\
                     InvocationID=0b5e0a1d6e1b4bb3a6a7f4e1c2d3e4f5\n";
        assert_eq!(
            units(shown),
            BTreeMap::from([
                (
                    ACTIVATION.to_owned(),
                    Shown {
                        unit: Unit::Failed("exit-code".into()),
                        invocation: Some("0b5e0a1d6e1b4bb3a6a7f4e1c2d3e4f5".into()),
                    }
                ),
                (REVERT.to_owned(), Shown::default()),
                (
                    TIMER.to_owned(),
                    Shown {
                        unit: Unit::Active,
                        invocation: None,
                    }
                ),
            ])
        );
    }
}
