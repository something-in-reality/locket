//! How a Mac switches to a system, as a pure function of the systems that it runs, boots and tries
//! ([`next`]).
//!
//! The profile is set to the system, and the launchd job [`LABEL`] started, which runs the profile's
//! `activate` apart from the kernel, so it survives a reload of the kernel's own job. A Mac tries a
//! system from before the job starts until the job has ended. A component that finds a trial was
//! restarted by it, and learns from the Mac how it ended.
//!
//! A Mac has no rollback: nix-darwin does not count boots, and nothing reverts an activation. A
//! failed activation leaves the profile at the new system, and the Mac in whatever state `activate`
//! left it when it failed. The system is then refused until a newer declaration.

use locket::schema::nix::{StorePath, Systems};
use system::Need;
use system::host::Unit;

/// The label of the launchd job that activates the system the profile points to.
pub(crate) const LABEL: &str = "org.nixos.locket-activate";

/// A step of a switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Act {
    /// Activates the declared system.
    Activate(Need),
    /// Ends the trial.
    End,
    /// Ends the trial of a system that the Mac does not run, which refuses the system: the Mac runs
    /// this one.
    Fail(StorePath),
}

/// Returns the step that switches a Mac with `systems` to the system that `need` names, or `None` if it
/// runs and boots that, and tries nothing.
pub(crate) fn next(need: &Need, systems: &Systems) -> Option<Act> {
    let target = &need.system.path;
    let Systems {
        runs, boots, tries, ..
    } = systems;
    let switched = runs == target && boots == target;
    match tries {
        Some(_) if switched => Some(Act::End),
        Some(tried) if tried == target && boots == target => Some(Act::Fail(runs.clone())),
        _ if switched => None,
        _ => Some(Act::Activate(need.clone())),
    }
}

/// Returns the state of the job described by the `launchctl print` output `printed`: active while it has
/// a process, which launchd starts before it says that the job is running, and failed where its last run
/// exited with a nonzero status, with that status as the reason.
pub(crate) fn job(printed: &str) -> Unit {
    let property = |name: &str| {
        printed
            .lines()
            .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix(" = "))
    };
    if property("pid").is_some() {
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
    use locket::schema::declaration::System;
    use locket::schema::test::{declaration, path};

    use super::*;

    /// Returns the need of the system `new`.
    fn new() -> Need {
        Need {
            system: System {
                path: path("new"),
                derivation: path("new.drv"),
            },
            thing: "derivation laptop".to_owned(),
            own: true,
            builder: declaration().builder,
            serial: 1,
        }
    }

    /// Returns the step toward `new` of a Mac that runs `runs`, boots `boots` and tries `tries`.
    fn toward_new(runs: &str, boots: &str, tries: Option<&str>) -> Option<Act> {
        let systems = Systems {
            runs: path(runs),
            boots: path(boots),
            tries: tries.map(path),
            refused: None,
        };
        next(&new(), &systems)
    }

    #[test]
    fn a_mac_activates_a_system_once() {
        let activate = Some(Act::Activate(new()));
        assert_eq!(toward_new("old", "old", None), activate);
        assert_eq!(toward_new("new", "new", None), None);
        // A newer declaration retries what an older one failed to activate.
        assert_eq!(toward_new("old", "new", None), activate);
        assert_eq!(toward_new("tried", "tried", Some("tried")), activate);
    }

    #[test]
    fn a_trial_that_restarted_the_component_ends_as_the_mac_says() {
        assert_eq!(toward_new("new", "new", Some("new")), Some(Act::End));
        let failed = Some(Act::Fail(path("old")));
        assert_eq!(toward_new("old", "new", Some("new")), failed);
        // It was restarted before it set the profile.
        let activate = Some(Act::Activate(new()));
        assert_eq!(toward_new("old", "old", Some("new")), activate);
    }

    #[test]
    fn a_job_is_read_from_launchctl() {
        let read = |state: &str, code: &str| {
            job(&format!(
                "system/{LABEL} = {{\n\tstate = {state}\n\tlast exit code = {code}\n}}\n"
            ))
        };
        // Right after its first start, a job is not yet `running`.
        for state in ["xpcproxy\n\tpid = 70", "running\n\tpid = 70"] {
            for code in ["(never exited)", "0", "1"] {
                assert_eq!(read(state, code), Unit::Active, "{state}, {code}");
            }
        }
        assert_eq!(read("not running", "(never exited)"), Unit::Inactive);
        assert_eq!(read("not running", "0"), Unit::Inactive);
        let failed = Unit::Failed("exit code 1".to_owned());
        assert_eq!(read("not running", "1"), failed);
    }
}
