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
//! 4. `Confirming`: in place, the rollback's timer is stopped, the profile set, the boot entry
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

use locket::schema::nix::{Stage, StorePath, SwitchError};
use nix_store::Error;
use nix_store::system::Step;

/// The transient unit of the rollback: its timer, and the service the timer starts, which reverts.
pub(crate) const ROLLBACK: &str = "locket-rollback";

/// The transient unit that activates the system under the rollback.
pub(crate) const SWITCH: &str = "locket-switch";

/// The rollback's timer.
pub(crate) const TIMER: &str = "locket-rollback.timer";

/// The rollback's service, which activates the system the profile names.
pub(crate) const REVERT: &str = "locket-rollback.service";

/// The service that activates the system under the rollback.
pub(crate) const ACTIVATION: &str = "locket-switch.service";

/// The service whose start confirms a counted boot, which the host's module states.
pub(crate) const CONFIRMED: &str = "locket-confirmed.service";

/// The setting that holds the [`ConfirmTimeout`], in seconds. The host's module reads it as the
/// longest `locket-boot-check.service` waits for a counted boot's confirmation.
pub(crate) const CONFIRM_TIMEOUT: &str = "confirm-timeout";

/// How long a switch, in place or booted, waits for its confirmation before it reverts.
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

/// The state of a systemd unit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Unit {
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
pub(crate) struct Shown {
    /// Its state, with systemd's result where it failed: `exit-code`, `signal`, `timeout`.
    pub(crate) unit: Unit,
    /// The id of its newest invocation, which its lines in the journal carry.
    pub(crate) invocation: Option<String>,
}

/// The assessment of the boot the host runs, as `systemd-bless-boot status` prints it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Assessment {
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
pub(crate) struct Observed {
    /// The system the host runs.
    pub(crate) current: StorePath,
    /// The system the profile names, which the host boots.
    pub(crate) profile: StorePath,
    /// The boot the host runs: Linux's `/proc/sys/kernel/random/boot_id`.
    pub(crate) boot_id: String,
    /// Whether the store holds the system switched to and its closure, as fetched this round.
    pub(crate) fetched: bool,
    /// Whether the system switched to boots another kernel, initrd or command line than the one
    /// the host runs, or drops or changes a mount of it.
    pub(crate) reboots: bool,
    /// The rollback's timer.
    pub(crate) timer: Unit,
    /// The rollback's service, which reverts.
    pub(crate) revert: Unit,
    /// The service that activates the system under the rollback.
    pub(crate) activation: Unit,
    /// The assessment of the boot the host runs.
    pub(crate) boot: Assessment,
    /// The service whose start confirms a counted boot, [`CONFIRMED`].
    pub(crate) confirmed: Unit,
}

/// A step of a NixOS host's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Act {
    /// Resets these units, which an earlier switch left failed.
    Reset(Vec<&'static str>),
    /// Starts the rollback's timer.
    Try,
    /// Activates the system in [`ACTIVATION`].
    Activate(StorePath),
    /// Reverts now: starts the rollback's service and stops its timer.
    Revert,
    /// Stops the rollback's timer, so the switch no longer reverts.
    Stop,
    /// Confirms the counted boot the host runs: starts [`CONFIRMED`].
    Confirm,
    /// Sets the profile to `system` and installs its boot entry, then publishes the switch's
    /// success; where either fails, sets the profile back to `previous` and activates it.
    Commit {
        /// The system switched to.
        system: StorePath,
        /// The system the profile names.
        previous: StorePath,
    },
    /// Sets the profile to `system`, installs its counted boot entry and reboots; where any
    /// fails, sets the profile back to `previous`.
    Boot {
        /// The system switched to.
        system: StorePath,
        /// The system the profile names.
        previous: StorePath,
    },
    /// Sets the profile back to `current`, the system the host runs, whose boot fell back, and
    /// installs its boot entry.
    Restore {
        /// The system the host runs.
        current: StorePath,
    },
}

/// Returns what the host does next toward `target`, given the stage of its switch to it, `None`
/// where none has begun, and what is observed of the host.
pub(crate) fn next(target: &StorePath, stage: Option<&Stage>, observed: &Observed) -> Step<Act> {
    let running = observed.current == *target;
    let booted_into = running && matches!(stage, Some(Stage::Rebooting { .. }));
    let unconfirmed =
        observed.boot == Assessment::Indeterminate && observed.confirmed != Unit::Active;
    if unconfirmed && !booted_into {
        return Step::Act(Act::Confirm);
    }
    let changing = [&observed.activation, &observed.revert].contains(&&Unit::Active);
    match stage {
        Some(Stage::Done(_)) => Step::Wait,
        _ if changing => Step::Poll,
        None => Step::Publish(Stage::Fetching),
        Some(Stage::Fetching) => fetching(observed, running),
        Some(Stage::Switching) => switching(target, observed, running),
        Some(Stage::Rebooting { boot_id }) => rebooting(target, observed, running, boot_id),
        Some(Stage::Confirming) => confirming(target, observed, running),
    }
}

/// Returns the step of a switch whose system is being fetched.
fn fetching(observed: &Observed, running: bool) -> Step<Act> {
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
        Step::Act(Act::Reset(failed))
    } else if observed.reboots {
        Step::Publish(Stage::Rebooting {
            boot_id: observed.boot_id.clone(),
        })
    } else if observed.timer == Unit::Active {
        Step::Publish(Stage::Switching)
    } else {
        Step::Act(Act::Try)
    }
}

/// Returns the step of a switch whose system `target` the host reboots into from the boot
/// `boot_id`.
fn rebooting(target: &StorePath, observed: &Observed, running: bool, boot_id: &str) -> Step<Act> {
    if observed.boot_id == boot_id {
        Step::Act(Act::Boot {
            system: target.clone(),
            previous: observed.profile.clone(),
        })
    } else if running {
        Step::Publish(Stage::Confirming)
    } else if observed.profile != observed.current {
        Step::Act(Act::Restore {
            current: observed.current.clone(),
        })
    } else {
        done(Err(SwitchError::Runs {
            current: observed.current.clone(),
        }))
    }
}

/// Returns the step of a switch whose system `target` is being activated under the rollback.
fn switching(target: &StorePath, observed: &Observed, running: bool) -> Step<Act> {
    let trial = observed.timer == Unit::Active;
    if let Unit::Failed(why) = &observed.activation {
        return if trial {
            Step::Act(Act::Revert)
        } else {
            failed(
                SwitchError::Activation {
                    result: why.clone(),
                },
                &observed.revert,
            )
        };
    }
    if let Unit::Failed(why) = &observed.revert {
        return done(Err(SwitchError::Revert {
            result: why.clone(),
        }));
    }
    match (trial, running) {
        (true, true) => Step::Publish(Stage::Confirming),
        (true, false) => Step::Act(Act::Activate(target.clone())),
        (false, _) => done(Err(SwitchError::Unconfirmed)),
    }
}

/// Returns the step of a switch to `target` the log has acknowledged the host running.
fn confirming(target: &StorePath, observed: &Observed, running: bool) -> Step<Act> {
    if let Unit::Failed(why) = &observed.revert {
        return done(Err(SwitchError::Revert {
            result: why.clone(),
        }));
    }
    match (observed.timer == Unit::Active, running) {
        (true, true) => Step::Act(Act::Stop),
        (true, false) => Step::Act(Act::Revert),
        (false, true) if observed.profile != *target => Step::Act(Act::Commit {
            system: target.clone(),
            previous: observed.profile.clone(),
        }),
        (false, true) => done(Ok(())),
        (false, false) => done(Err(SwitchError::Unconfirmed)),
    }
}

/// Returns the step that publishes the switch's outcome.
fn done(outcome: Result<(), SwitchError>) -> Step<Act> {
    Step::Publish(Stage::Done(outcome))
}

/// Returns the step that publishes the switch's failure `error`, or the revert's where it failed
/// too.
fn failed(error: SwitchError, revert: &Unit) -> Step<Act> {
    match revert {
        Unit::Failed(why) => done(Err(SwitchError::Revert {
            result: why.clone(),
        })),
        Unit::Inactive | Unit::Active => done(Err(error)),
    }
}

/// Returns each unit `systemctl show --property=Id,ActiveState,Result,InvocationID` describes in
/// `shown`, by its name.
pub(crate) fn units(shown: &str) -> BTreeMap<String, Shown> {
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
    use locket::schema::nix::Stage::{Confirming, Done, Fetching, Rebooting, Switching};
    use locket::schema::test::path;

    use super::*;

    /// The boot the host runs as each round begins.
    const BOOT: &str = "boot-1";

    /// Returns the system switched to.
    fn new() -> StorePath {
        path("system-new")
    }

    /// Returns what a round observes of a host that runs and boots `system-old`, holds the
    /// system switched to, and runs no unit of a switch, in a boot not counted.
    fn observed() -> Observed {
        Observed {
            current: path("system-old"),
            profile: path("system-old"),
            boot_id: BOOT.to_owned(),
            fetched: true,
            reboots: false,
            timer: Unit::Inactive,
            revert: Unit::Inactive,
            activation: Unit::Inactive,
            boot: Assessment::Clean,
            confirmed: Unit::Inactive,
        }
    }

    #[test]
    fn a_system_changing_linux_or_a_filesystem_is_booted_into() {
        let observed = Observed {
            reboots: true,
            ..observed()
        };
        let rebooting = Rebooting {
            boot_id: BOOT.to_owned(),
        };
        assert_eq!(
            next(&new(), Some(&Fetching), &observed),
            Step::Publish(rebooting)
        );
    }

    #[test]
    fn any_other_system_is_tried_in_place_under_a_timer() {
        assert_eq!(
            next(&new(), Some(&Fetching), &observed()),
            Step::Act(Act::Try)
        );
        let armed = Observed {
            timer: Unit::Active,
            ..observed()
        };
        assert_eq!(
            next(&new(), Some(&Fetching), &armed),
            Step::Publish(Switching)
        );
    }

    #[test]
    fn a_failed_activation_is_reverted_at_once() {
        let failed = Observed {
            timer: Unit::Active,
            activation: Unit::Failed("exit-code".to_owned()),
            ..observed()
        };
        assert_eq!(
            next(&new(), Some(&Switching), &failed),
            Step::Act(Act::Revert)
        );
        let reverted = Observed {
            timer: Unit::Inactive,
            ..failed
        };
        let error = SwitchError::Activation {
            result: "exit-code".to_owned(),
        };
        let published = Step::Publish(Done(Err(error)));
        assert_eq!(next(&new(), Some(&Switching), &reverted), published);
    }

    #[test]
    fn a_reboot_not_yet_taken_is_taken_again() {
        let rebooting = Rebooting {
            boot_id: BOOT.to_owned(),
        };
        let boot = Step::Act(Act::Boot {
            system: new(),
            previous: path("system-old"),
        });
        assert_eq!(next(&new(), Some(&rebooting), &observed()), boot);
    }

    #[test]
    fn a_fallen_back_boot_restores_the_profile_and_fails() {
        let rebooting = Rebooting {
            boot_id: "boot-0".to_owned(),
        };
        let fallen = Observed {
            profile: new(),
            ..observed()
        };
        let restore = Step::Act(Act::Restore {
            current: path("system-old"),
        });
        assert_eq!(next(&new(), Some(&rebooting), &fallen), restore);
        let runs = SwitchError::Runs {
            current: path("system-old"),
        };
        let published = Step::Publish(Done(Err(runs)));
        assert_eq!(next(&new(), Some(&rebooting), &observed()), published);
    }

    #[test]
    fn confirming_in_place_disarms_and_installs_the_entry() {
        let trial = Observed {
            current: new(),
            timer: Unit::Active,
            ..observed()
        };
        assert_eq!(
            next(&new(), Some(&Confirming), &trial),
            Step::Act(Act::Stop)
        );
        let disarmed = Observed {
            timer: Unit::Inactive,
            ..trial
        };
        let commit = Step::Act(Act::Commit {
            system: new(),
            previous: path("system-old"),
        });
        assert_eq!(next(&new(), Some(&Confirming), &disarmed), commit);
    }

    #[test]
    fn a_counted_boot_is_confirmed_before_any_step() {
        let counted = Observed {
            boot: Assessment::Indeterminate,
            ..observed()
        };
        let rebooting = Rebooting {
            boot_id: "boot-0".to_owned(),
        };
        let stages = [Fetching, Switching, rebooting, Confirming, Done(Ok(()))].map(Some);
        let steps = [None].into_iter().chain(stages);
        let steps: Vec<Step<Act>> = steps
            .map(|stage| next(&new(), stage.as_ref(), &counted))
            .collect();
        assert_eq!(steps, [const { Step::Act(Act::Confirm) }; 6]);
    }
}
