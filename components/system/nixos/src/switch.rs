//! The next step a NixOS host takes toward a system, as a pure function of the stage of the
//! host's switch to that system and of the observed state of the host.
//!
//! A switch is tried, confirmed when the database acknowledges `Confirming` while the host is
//! running the system, and reverted if it is not confirmed. An in-place switch is reverted by a
//! transient timer; a switch by reboot is reverted by systemd-boot's boot counting, with each
//! entry the profile installs counted for one boot.
//!
//! 1. `Fetching`: everything the host needs, including its system, is fetched. If the host is
//!    then running the system, the switch's success is published, unless the host would leave the
//!    system, because a rollback's timer is running or the profile points to another system; then
//!    `Confirming` is published. A system that changes Linux or a filesystem
//!    ([`reboots`](Observed::reboots)) is switched to by rebooting: `Rebooting` is published with
//!    the boot id the host reboots from, the profile is set, the system's counted boot entry is
//!    installed, and the host reboots. Any other system is tried in place: the transient timer
//!    [`TIMER`] is started, whose service [`REVERT`] activates the system the profile points to
//!    after the [`ConfirmTimeout`], and `Switching` is published.
//! 2. `Switching`: the system is activated with `switch-to-configuration test` in the transient
//!    unit [`ACTIVATION`], which keeps running if the kernel restarts. A failed activation is
//!    reverted immediately. Once the host is running the system, `Confirming` is published.
//! 3. `Rebooting`: if the boot id is unchanged, the reboot has not happened, and it is performed
//!    again. If the boot id has changed, either the host is running the system and `Confirming`
//!    is published, or the boot fell back (as boot counting does for a boot that is never
//!    confirmed), and the profile is set back to the running system before the switch's failure
//!    is published.
//! 4. `Confirming`: for an in-place switch, the rollback's timer is stopped, the profile is set,
//!    the boot entry is installed, and the switch's success is published. For a switch by reboot,
//!    the success is published.
//!
//! In every round, a counted boot that is not yet confirmed is confirmed first: the file
//! [`CONFIRMED`] is written in [`RUN`], which holds files for the current boot only.
//! `locket-boot-check.service` waits for the file before `boot-complete.target`, after which
//! systemd marks the boot as good. If it is not confirmed within its period, the check fails, the
//! host reboots, and systemd-boot falls back to the previous entry. The boot into a system that a
//! switch rebooted into is confirmed once the database has acknowledged `Confirming`. Any other
//! counted boot, such as a host's first boot of a system it switched to in place, is confirmed
//! once a round has read the database.
//!
//! Each step is computed from the observed state, so a component restarted at any step resumes
//! there. A switch starts in `Fetching`, because the host fetches what the declaration installs on
//! it whether or not its system changes.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::time::Duration;

use locket::schema::nix::{Stage, StorePath, SwitchError};
use system::Error;
use system::host::{Step, Unit};

/// The transient unit of the rollback: its timer, and the service the timer starts to revert.
pub(crate) const ROLLBACK: &str = "locket-rollback";

/// The transient unit that activates the system under the rollback.
pub(crate) const SWITCH: &str = "locket-switch";

/// The rollback's timer.
pub(crate) const TIMER: &str = "locket-rollback.timer";

/// The rollback's service, which activates the system the profile points to.
pub(crate) const REVERT: &str = "locket-rollback.service";

/// The service that activates the system under the rollback.
pub(crate) const ACTIVATION: &str = "locket-switch.service";

/// The directory of the kernel's files for the current boot, which the host's module creates.
pub(crate) const RUN: &str = "/run/locket";

/// The file in [`RUN`] whose existence confirms the current boot; `locket-boot-check.service`
/// waits for it.
pub(crate) const CONFIRMED: &str = "confirmed";

/// The setting that contains the [`ConfirmTimeout`], in seconds. The host's module uses it as the
/// maximum time `locket-boot-check.service` waits for a counted boot to be confirmed.
pub(crate) const CONFIRM_TIMEOUT: &str = "confirm-timeout";

/// How long a switch, in place or by reboot, waits for confirmation before it reverts.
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

/// The assessment of the host's current boot, as printed by `systemd-bless-boot status`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Assessment {
    /// No boot counting is in effect: the booted entry has no counter.
    #[default]
    Clean,
    /// The boot is counted and not yet marked good or bad.
    Indeterminate,
    /// The boot was marked good.
    Good,
    /// The boot was marked bad.
    Bad,
    /// The booted entry had no tries left.
    Dirty,
}

impl FromStr for Assessment {
    type Err = Error;

    /// Parses the output of `systemd-bless-boot status`.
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

/// The state of the host that a round observes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Observed {
    /// The system the host is running.
    pub(crate) current: StorePath,
    /// The system the profile points to, which the host boots.
    pub(crate) profile: StorePath,
    /// The id of the host's current boot, from Linux's `/proc/sys/kernel/random/boot_id`.
    pub(crate) boot_id: String,
    /// Whether the store contains the target system and its closure, fetched in this round.
    pub(crate) fetched: bool,
    /// Whether the target system boots a different kernel, initrd or command line from the
    /// running system, or removes or changes one of its mounts.
    pub(crate) reboots: bool,
    /// The rollback's timer.
    pub(crate) timer: Unit,
    /// The rollback's service, which reverts.
    pub(crate) revert: Unit,
    /// The service that activates the system under the rollback.
    pub(crate) activation: Unit,
    /// The assessment of the host's current boot.
    pub(crate) boot: Assessment,
    /// Whether the current boot is confirmed: the file [`CONFIRMED`] exists in [`RUN`].
    pub(crate) confirmed: bool,
}

/// A step specific to a NixOS host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Act {
    /// Resets these units, which an earlier switch left in the failed state.
    Reset(Vec<&'static str>),
    /// Starts the rollback's timer.
    Try,
    /// Activates the system in [`ACTIVATION`].
    Activate(StorePath),
    /// Reverts immediately: starts the rollback's service and stops its timer.
    Revert,
    /// Stops the rollback's timer, so the switch no longer reverts.
    Stop,
    /// Confirms the host's current counted boot by writing the file [`CONFIRMED`].
    Confirm,
    /// Sets the profile to `system` and installs its boot entry, then publishes the switch's
    /// success. If either fails, sets the profile back to `previous` and activates it.
    Commit {
        /// The target system.
        system: StorePath,
        /// The system the profile points to.
        previous: StorePath,
    },
    /// Sets the profile to `system`, installs its counted boot entry and reboots. If any of these
    /// fails, sets the profile back to `previous`.
    Boot {
        /// The target system.
        system: StorePath,
        /// The system the profile points to.
        previous: StorePath,
    },
    /// Sets the profile back to `current`, the system the host is running after its boot fell
    /// back, and installs its boot entry.
    Restore {
        /// The system the host is running.
        current: StorePath,
    },
}

/// Returns the next step the host takes toward `target`, given the stage of its switch to it
/// (`None` if no switch has started) and the observed state of the host.
pub(crate) fn next(target: &StorePath, stage: Option<&Stage>, observed: &Observed) -> Step<Act> {
    let running = observed.current == *target;
    let booted_into = running && matches!(stage, Some(Stage::Rebooting { .. }));
    let unconfirmed = observed.boot == Assessment::Indeterminate && !observed.confirmed;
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
    } else if running && observed.timer == Unit::Inactive && observed.profile == observed.current {
        done(Ok(()))
    } else if running {
        Step::Publish(Stage::Confirming)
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

/// Returns the step of a switch in which the host reboots from the boot `boot_id` into the
/// system `target`.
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

/// Returns the step of a switch to `target` after the database has acknowledged that the host is
/// running it. A host that no longer runs it, as after a boot into it that fell back before it
/// was confirmed, has its profile set back to the system it runs before the switch fails.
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
        (false, false) if observed.profile != observed.current => Step::Act(Act::Restore {
            current: observed.current.clone(),
        }),
        (false, false) => done(Err(SwitchError::Unconfirmed)),
    }
}

/// Returns the step that publishes the switch's outcome.
fn done(outcome: Result<(), SwitchError>) -> Step<Act> {
    Step::Publish(Stage::Done(outcome))
}

/// Returns the step that publishes the switch's failure `error`, or the revert's failure if the
/// revert also failed.
fn failed(error: SwitchError, revert: &Unit) -> Step<Act> {
    match revert {
        Unit::Failed(why) => done(Err(SwitchError::Revert {
            result: why.clone(),
        })),
        Unit::Inactive | Unit::Active => done(Err(error)),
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
    use locket::schema::nix::Stage::{Confirming, Done, Fetching, Rebooting, Switching};
    use locket::schema::test::path;

    use super::*;

    /// The id of the host's boot at the start of each round.
    const BOOT: &str = "boot-1";

    /// Returns the target system.
    fn new() -> StorePath {
        path("system-new")
    }

    /// Returns the observed state of a host that runs and boots `system-old`, has the target
    /// system in its store, and is running none of a switch's units, in an uncounted boot.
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
            confirmed: false,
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
    fn a_host_that_runs_the_system_keeps_it() {
        let running = Observed {
            current: new(),
            profile: new(),
            ..observed()
        };
        let step = |observed: &Observed| next(&new(), Some(&Fetching), observed);
        assert_eq!(step(&running), Step::Publish(Done(Ok(()))));
        let trial = Observed {
            timer: Unit::Active,
            ..running.clone()
        };
        assert_eq!(step(&trial), Step::Publish(Confirming));
        let uninstalled = Observed {
            profile: path("system-old"),
            ..running
        };
        assert_eq!(step(&uninstalled), Step::Publish(Confirming));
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
    fn a_boot_that_falls_back_after_confirming_restores_the_profile_and_fails() {
        let fallen = Observed {
            profile: new(),
            ..observed()
        };
        let restore = Step::Act(Act::Restore {
            current: path("system-old"),
        });
        assert_eq!(next(&new(), Some(&Confirming), &fallen), restore);
        let published = Step::Publish(Done(Err(SwitchError::Unconfirmed)));
        assert_eq!(next(&new(), Some(&Confirming), &observed()), published);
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
