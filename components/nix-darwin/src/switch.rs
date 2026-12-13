//! The next step a Mac takes toward a system, as a pure function of the stage of its switch to
//! that system and of the observed state of the Mac.
//!
//! A switch does what `darwin-rebuild switch` does, without rollback. In `Fetching`, everything
//! the Mac needs, including its system, is fetched. In `Switching`, the profile is set to the
//! system and the launchd job [`LABEL`] is started; the job runs the profile's `activate`
//! separately from the kernel. Once the job has exited, the outcome is published: either the Mac
//! is running the system, or the reason it is not. If the current round did not start the job,
//! as after a restart of the component, it starts the job again. A switch starts in `Fetching`;
//! if the Mac is already running the system once fetching is done, as on a Mac that `deploy`
//! installed, the switch publishes that it is running it.
//!
//! A Mac has no rollback: nix-darwin does not count boots, and nothing reverts an activation. A
//! failed activation leaves the profile pointing at the new system, and the Mac in whatever state
//! `activate` left it when it failed. The switch's failure is published with
//! the job's last lines, and the Mac changes again only on a switch to another system.

use locket::schema::nix::{Stage, StorePath, SwitchError};
use nix_store::system::Step;

/// The label of the launchd job that activates the system the profile points to.
pub(crate) const LABEL: &str = "org.nixos.locket-activate";

/// The state of the activation's launchd job, as `launchctl print` describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Job {
    /// Not running, and either its last run exited with 0 or it has never run.
    #[default]
    Ended,
    /// Running.
    Running,
    /// Not running, and its last run exited with a nonzero status. Contains the reason: the last
    /// lines it wrote, or its status.
    Failed(String),
}

/// The state of the Mac that a round observes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Observed {
    /// The system the Mac is running.
    pub(crate) current: StorePath,
    /// Whether the store contains the target system and its closure, fetched in this round.
    pub(crate) fetched: bool,
    /// Whether this round started the activation of the target system.
    pub(crate) activated: bool,
    /// The activation's job.
    pub(crate) job: Job,
}

/// A step specific to a Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Act {
    /// Sets the profile to this system and starts the activation's job.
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
        Some(Stage::Fetching) => Step::Publish(Stage::Switching),
        Some(Stage::Done(_)) => Step::Wait,
        Some(_) => match (&observed.job, running, observed.activated) {
            (Job::Running, _, _) => Step::Poll,
            (_, true, _) => Step::Publish(Stage::Done(Ok(()))),
            (Job::Failed(why), false, true) => {
                Step::Publish(Stage::Done(Err(SwitchError::Activation {
                    result: why.clone(),
                })))
            }
            (Job::Ended, false, true) => Step::Publish(Stage::Done(Err(SwitchError::Runs {
                current: observed.current.clone(),
            }))),
            (_, false, false) => Step::Act(Act::Activate(target.clone())),
        },
    }
}

/// Returns the state of the job described by the `launchctl print` output `printed`.
pub(crate) fn job(printed: &str) -> Job {
    let property = |name: &str| {
        printed
            .lines()
            .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix(" = "))
    };
    if property("state") == Some("running") {
        return Job::Running;
    }
    let exited = property("last exit code");
    let status = exited.and_then(|code| code.split(':').next()?.trim().parse::<i32>().ok());
    match (exited, status) {
        (Some(code), Some(status)) if status != 0 => Job::Failed(format!("exit code {code}")),
        _ => Job::Ended,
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
    /// system in its store, where the round has not started the activation and the activation is
    /// not running.
    fn observed() -> Observed {
        Observed {
            current: path("system-old"),
            fetched: true,
            activated: false,
            job: Job::Ended,
        }
    }

    #[test]
    fn a_mac_fetches_then_switches_where_it_does_not_run_the_system() {
        let unfetched = Observed {
            fetched: false,
            ..observed()
        };
        assert_eq!(next(&new(), Some(&Fetching), &unfetched), Step::Fetch);
        assert_eq!(
            next(&new(), Some(&Fetching), &observed()),
            Step::Publish(Switching)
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
    fn a_switch_whose_round_did_not_start_the_job_starts_it() {
        let activate = Step::Act(Act::Activate(new()));
        assert_eq!(next(&new(), Some(&Switching), &observed()), activate);
    }

    #[test]
    fn a_failed_job_ends_the_switch_with_its_last_lines() {
        let failed = Observed {
            activated: true,
            job: Job::Failed("error: activation".to_owned()),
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
            job: Job::Running,
            ..failed
        };
        assert_eq!(next(&new(), Some(&Switching), &running), Step::Poll);
    }
}
