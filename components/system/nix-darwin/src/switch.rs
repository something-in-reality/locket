//! The next step a Mac takes toward a system, as a pure function of the stage of its switch to
//! that system and of the observed state of the Mac.
//!
//! A switch does what `darwin-rebuild switch` does, without rollback. In `Fetching`, everything
//! the Mac needs, including its system, is fetched; then the profile is set to the system and the
//! launchd job [`LABEL`] is started, which runs the profile's `activate` separately from the
//! kernel, and the switch is published at `Switching`. In `Switching`, the job's last run is the
//! switch's, recorded and not remembered: once the job has exited, the outcome is published,
//! either that the Mac is running the system or the reason it is not. A switch starts in
//! `Fetching`; if the Mac is already running the system once fetching is done, as on a Mac that
//! `deploy` installed, the switch publishes that it is running it.
//!
//! A Mac has no rollback: nix-darwin does not count boots, and nothing reverts an activation. A
//! failed activation leaves the profile pointing at the new system, and the Mac in whatever state
//! `activate` left it when it failed. The switch's failure is published with
//! the job's last lines, and the Mac changes again only on a switch to another system.

use locket::schema::nix::{Stage, StorePath, SwitchError};
use system::host::{Step, Unit};

/// The label of the launchd job that activates the system the profile points to.
pub(crate) const LABEL: &str = "org.nixos.locket-activate";

/// The state of the Mac that a round observes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Observed {
    /// The system the Mac is running.
    pub(crate) current: StorePath,
    /// Whether the store contains the target system and its closure, fetched in this round.
    pub(crate) fetched: bool,
    /// The activation's job.
    pub(crate) job: Unit,
}

/// A step specific to a Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Act {
    /// Sets the profile to this system and starts the activation's job, after which the switch
    /// is at `Switching`.
    Activate(StorePath),
}

/// Returns the next step the Mac takes toward `target`, given the stage of its switch to it
/// (`None` if no switch has started) and the observed state of the Mac.
pub(crate) fn next(target: &StorePath, stage: Option<&Stage>, observed: &Observed) -> Step<Act> {
    let running = observed.current == *target;
    match stage {
        None => Step::Publish(Stage::Fetching),
        Some(Stage::Fetching) if !observed.fetched => Step::Fetch,
        Some(Stage::Fetching) if running => Step::Publish(Stage::Done(Ok(()))),
        Some(Stage::Fetching) if observed.job == Unit::Active => Step::Poll,
        Some(Stage::Fetching) => Step::Act(Act::Activate(target.clone())),
        Some(Stage::Done(_)) => Step::Wait,
        Some(_) => match (&observed.job, running) {
            (Unit::Active, _) => Step::Poll,
            (_, true) => Step::Publish(Stage::Done(Ok(()))),
            (Unit::Failed(why), false) => {
                Step::Publish(Stage::Done(Err(SwitchError::Activation {
                    result: why.clone(),
                })))
            }
            (Unit::Inactive, false) => Step::Publish(Stage::Done(Err(SwitchError::Runs {
                current: observed.current.clone(),
            }))),
        },
    }
}

/// Returns the state of the job described by the `launchctl print` output `printed`: failed where
/// its last run exited with a nonzero status, with that status as the reason.
pub(crate) fn job(printed: &str) -> Unit {
    let property = |name: &str| {
        printed
            .lines()
            .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix(" = "))
    };
    if property("state") == Some("running") {
        return Unit::Active;
    }
    let exited = property("last exit code");
    let status = exited.and_then(|code| code.split(':').next()?.trim().parse::<i32>().ok());
    match (exited, status) {
        (Some(code), Some(status)) if status != 0 => Unit::Failed(format!("exit code {code}")),
        _ => Unit::Inactive,
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::nix::Stage::{Done, Fetching, Switching};
    use locket::schema::test::path;

    use super::*;

    /// Returns the target system.
    fn new() -> StorePath {
        path("system-new")
    }

    /// Returns the observed state of a Mac that is running `system-old` and has the target
    /// system in its store, where the activation's job is not running.
    fn observed() -> Observed {
        Observed {
            current: path("system-old"),
            fetched: true,
            job: Unit::Inactive,
        }
    }

    #[test]
    fn a_mac_fetches_then_activates_where_it_does_not_run_the_system() {
        let unfetched = Observed {
            fetched: false,
            ..observed()
        };
        assert_eq!(next(&new(), Some(&Fetching), &unfetched), Step::Fetch);
        assert_eq!(
            next(&new(), Some(&Fetching), &observed()),
            Step::Act(Act::Activate(new()))
        );
        let running = Observed {
            current: new(),
            ..observed()
        };
        assert_eq!(
            next(&new(), Some(&Fetching), &running),
            Step::Publish(Done(Ok(())))
        );
    }

    #[test]
    fn a_switch_at_switching_ends_with_the_jobs_last_run_and_never_starts_it_again() {
        let runs = SwitchError::Runs {
            current: path("system-old"),
        };
        let ended = Step::Publish(Done(Err(runs)));
        assert_eq!(next(&new(), Some(&Switching), &observed()), ended);
    }

    #[test]
    fn a_failed_job_ends_the_switch_with_its_last_lines() {
        let failed = Observed {
            job: Unit::Failed("error: activation".to_owned()),
            ..observed()
        };
        let error = SwitchError::Activation {
            result: "error: activation".to_owned(),
        };
        assert_eq!(
            next(&new(), Some(&Switching), &failed),
            Step::Publish(Done(Err(error)))
        );
        let running = Observed {
            job: Unit::Active,
            ..failed
        };
        assert_eq!(next(&new(), Some(&Switching), &running), Step::Poll);
    }
}
