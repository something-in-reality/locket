//! What a NixOS host does next toward a system: a pure function of the stage of the host's switch
//! to it and of what is observed of the host.
//!
//! A switch is tried, confirmed by the log's acknowledgement of `Confirming` while the host runs
//! the system, and reverted where it is not confirmed: in place by a transient timer, and booted
//! by systemd-boot's boot counting, each entry the profile installs counted for one boot.
//!
//! 1. `Fetching`: what the host holds is fetched, its system among it. A host that then runs the
//!    system publishes the switch's success. A system that
//!    changes Linux or a filesystem ([`reboots`](Observed::reboots)) is booted into:
//!    `Rebooting` is published with the boot id the host reboots from, the profile set, the
//!    system's counted boot entry installed, and the host rebooted. Any other system is tried in
//!    place: the transient timer [`TIMER`] is started, whose service [`REVERT`] activates the
//!    system the profile names after the [`ConfirmTimeout`], and `Switching` is published.
//! 2. `Switching`: the system is activated with `switch-to-configuration test` in the transient
//!    unit [`ACTIVATION`], which a restart of the kernel leaves running. An activation that fails
//!    is reverted at once. Once the host runs the system, `Confirming` is published.
//! 3. `Rebooting`: under the same boot id the reboot has not happened, and is done again. Under
//!    another, the host runs the system, and `Confirming` is published; or its boot fell back,
//!    as boot counting does for a boot never confirmed, and the profile is set back to the system
//!    the host runs before the switch's failure is published.
//! 4. `Confirming`: in place, the trial's timer is stopped, the profile set, the boot entry
//!    installed, and the switch's success published; booted, the success is published.
//!
//! A counted boot that is not yet confirmed is confirmed first, in every round: [`CONFIRMED`] is
//! started, which `locket-boot-check.service` waits for before `boot-complete.target`, after which
//! systemd blesses the boot. Unconfirmed within its period, the check fails and the host reboots,
//! and systemd-boot falls back to the entry before. The boot of a system a switch has booted into
//! is confirmed once the log has acknowledged `Confirming`; any other counted boot, as a host's
//! first boot of a system it was switched to in place, once a round has read the log.
//!
//! Each step is taken from what is observed, so a component restarted at any step resumes there.
//! A switch begins `Fetching`, as the host fetches what the declaration places on it whether or
//! not its system changes.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::time::Duration;

use locket::schema::nix::{Stage, StorePath};
use nix_store::Error;

/// The transient unit of a trial: its timer, and the service the timer starts, which reverts.
pub const ROLLBACK: &str = "locket-rollback";

/// The transient unit that activates the system on trial.
pub const SWITCH: &str = "locket-switch";

/// The trial's timer.
pub const TIMER: &str = "locket-rollback.timer";

/// The trial's service, which activates the system the profile names.
pub const REVERT: &str = "locket-rollback.service";

/// The service that activates the system on trial.
pub const ACTIVATION: &str = "locket-switch.service";

/// The service whose start confirms a counted boot, which the host's module states.
pub const CONFIRMED: &str = "locket-confirmed.service";

/// The setting that holds the [`ConfirmTimeout`], in seconds. The host's module reads it as the
/// longest `locket-boot-check.service` waits for a counted boot's confirmation.
pub const CONFIRM_TIMEOUT: &str = "confirm-timeout";

/// How long a trial, in place or booted, waits for its confirmation before it reverts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfirmTimeout(pub Duration);

impl FromStr for ConfirmTimeout {
    type Err = std::num::ParseIntError;

    /// Parses a whole number of seconds.
    fn from_str(s: &str) -> Result<ConfirmTimeout, Self::Err> {
        s.trim()
            .parse()
            .map(|seconds| ConfirmTimeout(Duration::from_secs(seconds)))
    }
}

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

/// The assessment of the boot the host runs, as `systemd-bless-boot status` prints it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Assessment {
    /// No boot counting is in effect: the entry booted carries no counter.
    #[default]
    Clean,
    /// The boot is counted and not yet marked good or bad.
    Indeterminate,
    /// The boot was marked good.
    Good,
    /// The boot was marked bad.
    Bad,
    /// The entry booted had no tries left.
    Dirty,
}

impl FromStr for Assessment {
    type Err = Error;

    /// Parses what `systemd-bless-boot status` prints.
    fn from_str(s: &str) -> Result<Assessment, Error> {
        match s.trim() {
            "clean" => Ok(Assessment::Clean),
            "indeterminate" => Ok(Assessment::Indeterminate),
            "good" => Ok(Assessment::Good),
            "bad" => Ok(Assessment::Bad),
            "dirty" => Ok(Assessment::Dirty),
            other => Err(Error::Invalid {
                what: "boot assessment",
                value: other.to_owned(),
            }),
        }
    }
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
    /// Whether the store holds the system switched to and its closure, as fetched this round.
    pub fetched: bool,
    /// Whether the system switched to boots another kernel, initrd or command line than the one
    /// the host runs, or drops or changes a mount of it.
    pub reboots: bool,
    /// The trial's timer.
    pub timer: Unit,
    /// The trial's service, which reverts.
    pub revert: Unit,
    /// The service that activates the system on trial.
    pub activation: Unit,
    /// The assessment of the boot the host runs.
    pub boot: Assessment,
    /// The service whose start confirms a counted boot, [`CONFIRMED`].
    pub confirmed: Unit,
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
    /// Fetches what the host holds: its system and each app placed on it.
    Fetch,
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
    /// Confirms the counted boot the host runs: starts [`CONFIRMED`].
    Confirm,
    /// Sets the profile to the system and installs its boot entry, then publishes the switch's
    /// success; where either fails, sets the profile back to `previous` and activates it.
    Commit {
        /// The system the profile names.
        previous: StorePath,
    },
    /// Sets the profile to the system, installs its counted boot entry and reboots; where any
    /// fails, sets the profile back to `previous`.
    Boot {
        /// The system the profile names.
        previous: StorePath,
    },
    /// Sets the profile back to the system the host runs, whose boot fell back, and installs its
    /// boot entry.
    Restore,
}

/// Returns what the host does next toward `target`, given the stage of its switch to it, `None`
/// where none has begun, and what is observed of the host.
pub fn next(target: &StorePath, stage: Option<&Stage>, observed: &Observed) -> Step {
    let running = observed.current == *target;
    let booted_into = running && matches!(stage, Some(Stage::Rebooting { .. }));
    let unconfirmed =
        observed.boot == Assessment::Indeterminate && observed.confirmed != Unit::Active;
    if unconfirmed && !booted_into {
        return Step::Confirm;
    }
    let changing = [&observed.activation, &observed.revert].contains(&&Unit::Active);
    match stage {
        Some(Stage::Done(_)) => Step::Wait,
        _ if changing => Step::Poll,
        None => Step::Publish(Stage::Fetching),
        Some(Stage::Fetching) => fetching(observed, running),
        Some(Stage::Switching) => switching(observed, running),
        Some(Stage::Rebooting { boot_id }) => rebooting(observed, running, boot_id),
        Some(Stage::Confirming) => confirming(target, observed, running),
    }
}

/// Returns the step of a switch whose system is being fetched.
fn fetching(observed: &Observed, running: bool) -> Step {
    let units = [
        (ACTIVATION, &observed.activation),
        (REVERT, &observed.revert),
    ];
    let failed: Vec<&'static str> = units
        .into_iter()
        .filter(|(_, unit)| matches!(unit, Unit::Failed(_)))
        .map(|(name, _)| name)
        .collect();
    if !observed.fetched {
        Step::Fetch
    } else if running {
        done(Ok(()))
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
fn rebooting(observed: &Observed, running: bool, boot_id: &str) -> Step {
    if observed.boot_id == boot_id {
        Step::Boot {
            previous: observed.profile.clone(),
        }
    } else if running {
        Step::Publish(Stage::Confirming)
    } else if observed.profile != observed.current {
        Step::Restore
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

/// Returns the step of a switch to `target` the log has acknowledged the host running.
fn confirming(target: &StorePath, observed: &Observed, running: bool) -> Step {
    if let Unit::Failed(why) = &observed.revert {
        return done(Err(format!("revert failed: {why}")));
    }
    match (observed.timer == Unit::Active, running) {
        (true, true) => Step::Stop,
        (true, false) => Step::Revert,
        (false, true) if observed.profile != *target => Step::Commit {
            previous: observed.profile.clone(),
        },
        (false, true) => done(Ok(())),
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
        "not confirmed within the confirm timeout; reverted".to_owned()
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

    /// Returns a host that runs and boots `OLD` from a boot no counter counts, has fetched
    /// `NEW`, which it reaches in place, and has every unit inactive.
    fn old() -> Observed {
        Observed {
            current: path(OLD),
            profile: path(OLD),
            boot_id: "1".into(),
            fetched: true,
            reboots: false,
            timer: Unit::Inactive,
            revert: Unit::Inactive,
            activation: Unit::Inactive,
            boot: Assessment::Clean,
            confirmed: Unit::Inactive,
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

    /// Returns a host that has rebooted into `NEW` under the boot id `2`, its boot counted and
    /// not yet confirmed.
    fn booted() -> Observed {
        Observed {
            current: path(NEW),
            profile: path(NEW),
            boot_id: "2".into(),
            reboots: true,
            boot: Assessment::Indeterminate,
            ..old()
        }
    }

    fn step(stage: Option<Stage>, observed: Observed) -> Step {
        next(&path(NEW), stage.as_ref(), &observed)
    }

    fn failure(reason: &str) -> Step {
        done(Err(reason.into()))
    }

    fn rebooting() -> Option<Stage> {
        Some(Stage::Rebooting {
            boot_id: "1".into(),
        })
    }

    const UNCONFIRMED: &str = "not confirmed within the confirm timeout; reverted";

    #[test]
    fn a_host_begins_a_switch_to_a_system_it_does_not_run_and_publishes_that_it_runs_one_no_switch_is_to()
     {
        assert_eq!(step(None, old()), Step::Publish(Stage::Fetching));
        let running = Observed {
            current: path(NEW),
            ..old()
        };
        assert_eq!(step(None, running.clone()), Step::Publish(Stage::Fetching));
        assert_eq!(step(Some(Stage::Fetching), running), done(Ok(())));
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
    fn a_fetched_system_is_tried_once_earlier_failures_are_reset() {
        let fetching = || Some(Stage::Fetching);
        let unfetched = Observed {
            fetched: false,
            ..old()
        };
        assert_eq!(step(fetching(), unfetched), Step::Fetch);
        let left = Observed {
            activation: Unit::Failed("exit-code".into()),
            revert: Unit::Failed("signal".into()),
            ..old()
        };
        assert_eq!(
            step(fetching(), left),
            Step::Reset(vec![ACTIVATION, REVERT])
        );
        assert_eq!(step(fetching(), old()), Step::Try);
        let started = Observed {
            timer: Unit::Active,
            ..old()
        };
        assert_eq!(step(fetching(), started), Step::Publish(Stage::Switching));
    }

    #[test]
    fn a_failed_fetch_leaves_the_switch_fetching_and_is_taken_again() {
        let unfetched = Observed {
            fetched: false,
            activation: Unit::Failed("exit-code".into()),
            ..old()
        };
        for _ in 0..3 {
            assert_eq!(step(Some(Stage::Fetching), unfetched.clone()), Step::Fetch);
        }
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
        assert_eq!(step(Some(Stage::Fetching), reboots.clone()), publish);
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
    fn a_host_booted_into_the_system_publishes_confirming_before_it_confirms_the_boot() {
        assert_eq!(
            step(rebooting(), booted()),
            Step::Publish(Stage::Confirming)
        );
        assert_eq!(step(Some(Stage::Confirming), booted()), Step::Confirm);
        let confirmed = Observed {
            confirmed: Unit::Active,
            ..booted()
        };
        assert_eq!(step(Some(Stage::Confirming), confirmed), done(Ok(())));
    }

    #[test]
    fn a_boot_that_fell_back_sets_the_profile_back_then_publishes_the_failure() {
        let fell_back = Observed {
            current: path(OLD),
            boot: Assessment::Clean,
            ..booted()
        };
        assert_eq!(step(rebooting(), fell_back.clone()), Step::Restore);
        let restored = Observed {
            profile: path(OLD),
            ..fell_back
        };
        assert_eq!(
            step(rebooting(), restored),
            failure(&format!("boot fell back to `{OLD}`"))
        );
    }

    #[test]
    fn a_counted_boot_is_confirmed_first_whatever_the_stage() {
        let counted = Observed {
            boot: Assessment::Indeterminate,
            ..old()
        };
        for stage in [
            None,
            Some(Stage::Fetching),
            rebooting(),
            Some(Stage::Done(Ok(()))),
            Some(Stage::Done(Err("reverted".into()))),
        ] {
            assert_eq!(
                step(stage.clone(), counted.clone()),
                Step::Confirm,
                "{stage:?}"
            );
        }
        let confirmed = Observed {
            confirmed: Unit::Active,
            ..counted.clone()
        };
        assert_eq!(step(Some(Stage::Done(Ok(()))), confirmed), Step::Wait);
        for boot in [Assessment::Clean, Assessment::Good, Assessment::Dirty] {
            let assessed = Observed {
                boot,
                ..counted.clone()
            };
            assert_eq!(step(Some(Stage::Done(Ok(()))), assessed), Step::Wait);
        }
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
    fn a_confirmed_trial_is_stopped_then_committed_then_published() {
        let confirming = || Some(Stage::Confirming);
        assert_eq!(step(confirming(), on_trial()), Step::Stop);
        let stopped = Observed {
            timer: Unit::Inactive,
            ..on_trial()
        };
        assert_eq!(
            step(confirming(), stopped.clone()),
            Step::Commit {
                previous: path(OLD)
            }
        );
        let committed = Observed {
            profile: path(NEW),
            ..stopped
        };
        assert_eq!(step(confirming(), committed), done(Ok(())));
        let elsewhere = Observed {
            current: path(OLD),
            ..on_trial()
        };
        assert_eq!(step(confirming(), elsewhere), Step::Revert);
    }

    #[test]
    fn a_trial_s_period_is_a_whole_number_of_seconds() {
        assert_eq!("600".parse(), Ok(ConfirmTimeout(Duration::from_mins(10))));
        assert!("10min".parse::<ConfirmTimeout>().is_err());
    }

    #[test]
    fn a_boot_s_assessment_is_read_from_systemd_bless_boot_status() {
        for (printed, assessment) in [
            ("clean\n", Assessment::Clean),
            ("indeterminate\n", Assessment::Indeterminate),
            ("good\n", Assessment::Good),
            ("bad\n", Assessment::Bad),
            ("dirty\n", Assessment::Dirty),
        ] {
            assert_eq!(printed.parse::<Assessment>().ok(), Some(assessment));
        }
        assert!(matches!(
            "unknown".parse::<Assessment>(),
            Err(Error::Invalid { .. })
        ));
    }

    #[test]
    fn units_read_from_systemctl_show_by_name() {
        let shown = "Id=locket-rollback.timer\nActiveState=active\nResult=success\nInvocationID=\n\n\
                     Id=locket-rollback.service\nActiveState=inactive\nResult=success\nInvocationID=\n\n\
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
