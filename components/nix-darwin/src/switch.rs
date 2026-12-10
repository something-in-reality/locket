//! What a Mac does next toward a system: a pure function of the stage of its switch to it and of
//! what is observed of the Mac.
//!
//! A switch does what `darwin-rebuild switch` does, with no trial: `Substituting`, the system and
//! its closure are substituted from the cache; `Switching`, the profile is set to it and the
//! launchd job [`LABEL`] started, which runs the profile's `activate` apart from the kernel; once
//! the job has exited, the outcome is published: the Mac runs the system, or why it does not. A
//! switch whose round did not start the job, as after a restart of the component, starts it
//! again. A switch begins as [`system::begin`] states: a Mac that runs the system with no switch
//! to it, as one `deploy` brought in, publishes that it runs it.
//!
//! A Mac has no trial: nix-darwin counts no boot, and nothing reverts an activation. A failed
//! activation leaves the profile naming the system switched to, and the Mac as far as `activate`
//! changed it before it failed; the switch's failure is published with
//! the job's last lines, and the Mac changes again only at a switch to another system.

use locket::schema::nix::{Stage, StorePath};
use nix_store::system;

/// The label of the launchd job that runs the activation of the system the profile names.
pub const LABEL: &str = "org.nixos.locket-activate";

/// The state of the activation's launchd job, as `launchctl print` describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Job {
    /// Not running, its last run exited 0, or it has not run.
    #[default]
    Ended,
    /// Running.
    Running,
    /// Not running, its last run exited with another status, with why: the last lines it wrote,
    /// or its status.
    Failed(String),
}

/// What a round observes of the Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// The system the Mac runs.
    pub current: StorePath,
    /// Whether the store holds the system switched to and its closure, as substituted this round.
    pub substituted: bool,
    /// Whether this round started the activation of the system switched to.
    pub activated: bool,
    /// The activation's job.
    pub job: Job,
}

/// What a round does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing, until the next declaration.
    Wait,
    /// Nothing yet: the activation runs, which the round observes again after a pause.
    Poll,
    /// Publishes the switch at this stage.
    Publish(Stage),
    /// Substitutes the system and its closure from the cache.
    Substitute,
    /// Sets the profile to the system and starts the activation's job.
    Activate,
}

/// Returns what the Mac does next toward `target`, given the stage of its switch to it, `None`
/// where none has begun, and what is observed of the Mac.
pub fn next(target: &StorePath, stage: Option<&Stage>, observed: &Observed) -> Step {
    let running = observed.current == *target;
    match stage {
        None => Step::Publish(system::begin(target, &observed.current)),
        Some(Stage::Substituting) if observed.substituted => Step::Publish(Stage::Switching),
        Some(Stage::Substituting) => Step::Substitute,
        Some(Stage::Done(_)) => Step::Wait,
        Some(_) => match (&observed.job, running, observed.activated) {
            (Job::Running, _, _) => Step::Poll,
            (_, true, _) => Step::Publish(Stage::Done(Ok(()))),
            (Job::Failed(why), false, true) => {
                Step::Publish(Stage::Done(Err(format!("activation failed: {why}"))))
            }
            (Job::Ended, false, true) => {
                let runs = format!("activated, and the host runs `{}`", observed.current);
                Step::Publish(Stage::Done(Err(runs)))
            }
            (_, false, false) => Step::Activate,
        },
    }
}

/// Returns the state of the job `launchctl print` describes in `printed`.
pub fn job(printed: &str) -> Job {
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
    use super::*;

    const NEW: &str = "/nix/store/11111111111111111111111111111111-darwin-system-mac";
    const OLD: &str = "/nix/store/22222222222222222222222222222222-darwin-system-mac";

    fn observed(current: &str, substituted: bool, activated: bool, job: Job) -> Observed {
        Observed {
            current: StorePath(current.into()),
            substituted,
            activated,
            job,
        }
    }

    fn step(stage: Option<Stage>, observed: Observed) -> Step {
        next(&StorePath(NEW.into()), stage.as_ref(), &observed)
    }

    #[test]
    fn a_mac_begins_a_switch_to_a_system_it_does_not_run_and_publishes_that_it_runs_one_no_switch_is_to()
     {
        let old = observed(OLD, false, false, Job::Ended);
        assert_eq!(step(None, old), Step::Publish(Stage::Substituting));
        assert_eq!(
            step(None, observed(NEW, false, false, Job::Ended)),
            Step::Publish(Stage::Done(Ok(())))
        );
    }

    #[test]
    fn a_substituted_system_s_job_is_started_observed_and_its_outcome_published() {
        let substituting = || Some(Stage::Substituting);
        let old = |substituted, activated, job| observed(OLD, substituted, activated, job);
        assert_eq!(
            step(substituting(), old(false, false, Job::Ended)),
            Step::Substitute
        );
        assert_eq!(
            step(substituting(), old(true, false, Job::Ended)),
            Step::Publish(Stage::Switching)
        );
        let switching = || Some(Stage::Switching);
        assert_eq!(
            step(switching(), old(false, false, Job::Ended)),
            Step::Activate
        );
        assert_eq!(
            step(switching(), old(false, true, Job::Running)),
            Step::Poll
        );
        assert_eq!(
            step(switching(), observed(NEW, false, true, Job::Ended)),
            Step::Publish(Stage::Done(Ok(())))
        );
        assert_eq!(
            step(
                switching(),
                old(false, true, Job::Failed("error: no disk".into()))
            ),
            Step::Publish(Stage::Done(Err("activation failed: error: no disk".into())))
        );
        assert_eq!(
            step(switching(), old(false, true, Job::Ended)),
            Step::Publish(Stage::Done(Err(format!(
                "activated, and the host runs `{OLD}`"
            ))))
        );
    }

    #[test]
    fn a_failed_substitution_leaves_the_switch_substituting_and_is_taken_again() {
        for _ in 0..3 {
            assert_eq!(
                step(
                    Some(Stage::Substituting),
                    observed(OLD, false, false, Job::Ended)
                ),
                Step::Substitute
            );
        }
    }

    #[test]
    fn a_job_this_round_did_not_start_is_waited_for_then_started_again() {
        let switching = || Some(Stage::Switching);
        assert_eq!(
            step(switching(), observed(OLD, false, false, Job::Running)),
            Step::Poll
        );
        let failed = observed(OLD, false, false, Job::Failed("exit code 1".into()));
        assert_eq!(step(switching(), failed), Step::Activate);
        assert_eq!(
            step(switching(), observed(NEW, false, false, Job::Ended)),
            Step::Publish(Stage::Done(Ok(())))
        );
    }

    #[test]
    fn a_switch_that_ended_is_not_begun_again() {
        for outcome in [Ok(()), Err("exit status 1".to_owned())] {
            let ended = observed(OLD, true, true, Job::Ended);
            assert_eq!(step(Some(Stage::Done(outcome)), ended), Step::Wait);
        }
    }

    #[test]
    fn the_job_is_read_from_launchctl_print() {
        let printed = |state: &str, code: &str| {
            format!(
                "system/{LABEL} = {{\n\tactive count = 0\n\tstate = {state}\n\n\
                 \tlast exit code = {code}\n}}\n"
            )
        };
        assert_eq!(job(&printed("running", "(never exited)")), Job::Running);
        assert_eq!(job(&printed("not running", "(never exited)")), Job::Ended);
        assert_eq!(job(&printed("not running", "0")), Job::Ended);
        assert_eq!(
            job(&printed("not running", "78: EX_CONFIG")),
            Job::Failed("exit code 78: EX_CONFIG".into())
        );
    }
}
