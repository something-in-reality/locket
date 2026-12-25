//! How a Mac switches to a system, as a pure function of what it runs, boots and tries ([`next`]).
//! nix-darwin does not count boots, and nothing reverts an activation: one that fails leaves the
//! profile at the new system, and the Mac as it is, until a newer declaration.

use host::Need;
use host::Unit;
use locket::schema::nix::{StorePath, Systems};

/// The launchd job that activates the system that the profile names. It runs apart from the kernel,
/// so it survives a reload of the kernel's own job.
pub(crate) const LABEL: &str = "org.nixos.locket-activate";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Act {
    Activate(Need),
    End,
    /// Gives up the system that the Mac tries, as it runs this one.
    Fail(StorePath),
}

/// Returns the next step toward the system that `need` names. A component that finds a trial was
/// restarted by it, and learns from what the Mac runs how it ended, for the declaration that began it: a newer
/// one tries the system afresh.
pub(crate) fn next(need: &Need, systems: &Systems) -> Option<Act> {
    let target = &need.system.path;
    let Systems {
        runs,
        boots,
        tries,
        began,
        ..
    } = systems;
    let switched = runs == target && boots == target;
    let own = *began >= Some(need.serial);
    match tries {
        Some(_) if switched => Some(Act::End),
        Some(tried) if own && tried == target && boots == target => Some(Act::Fail(runs.clone())),
        _ if switched => None,
        _ => Some(Act::Activate(need.clone())),
    }
}

/// Returns the state of the job that `launchctl print` describes. It is active from when it has a
/// process, which is before launchd says that it is running.
pub(crate) fn job(printed: &str) -> Unit {
    if property(printed, "pid").is_some() {
        return Unit::Active;
    }
    match property(printed, "last exit code") {
        None | Some("0" | "(never exited)") => Unit::Inactive,
        Some(code) => Unit::Failed(format!("exit code {code}")),
    }
}

/// Returns the property `name` of the job that `launchctl print` describes.
pub(crate) fn property<'a>(printed: &'a str, name: &str) -> Option<&'a str> {
    let mut lines = printed.lines();
    lines.find_map(|line| line.trim().strip_prefix(name)?.strip_prefix(" = "))
}

#[cfg(test)]
mod tests {
    use locket::schema::declaration::{Declaration, System};
    use locket::schema::test::path;

    use super::*;

    #[test]
    fn a_job_has_failed_once_it_runs_no_more_and_did_not_exit_with_0() {
        let printed = |runs: u32, pid: &str, code: &str| {
            let state = if pid.is_empty() {
                "not running"
            } else {
                "running"
            };
            let job = format!(
                "system/org.nixos.locket-backup = {{\n\tactive count = 0\n\tstate = {state}\n\n\t\
                 program = /bin/sh\n\truns = {runs}\n{pid}\tlast exit code = {code}\n}}\n"
            );
            (super::job(&job), property(&job, "runs").map(str::to_owned))
        };
        let failed = |code: &str| Unit::Failed(format!("exit code {code}"));
        for (runs, pid, code, expected) in [
            (0, "", "(never exited)", Unit::Inactive),
            (1, "\tpid = 75022\n", "(never exited)", Unit::Active),
            (13, "\tpid = 75022\n", "1", Unit::Active),
            (13, "", "0", Unit::Inactive),
            (13, "", "1", failed("1")),
            (13, "", "78: EX_CONFIG", failed("78: EX_CONFIG")),
            (13, "", "-15", failed("-15")),
        ] {
            assert_eq!(
                printed(runs, pid, code),
                (expected, Some(runs.to_string())),
                "{code}"
            );
        }
    }

    #[test]
    fn a_trial_that_restarted_the_component_ends_as_the_mac_says() {
        let need = Need {
            system: System {
                path: path("new"),
                derivation: path("new.drv"),
            },
            resource: "derivation laptop".to_owned(),
            own: true,
            builder: Declaration::default().builder,
            serial: 1,
        };
        for (runs, boots, expected) in [
            ("new", "new", Act::End),
            ("old", "new", Act::Fail(path("old"))),
            // It was restarted before it set the profile.
            ("old", "old", Act::Activate(need.clone())),
        ] {
            let systems = Systems {
                runs: path(runs),
                boots: path(boots),
                tries: Some(path("new")),
                began: Some(1),
                refused: None,
            };
            assert_eq!(next(&need, &systems), Some(expected), "{systems:?}");
        }
        let systems = Systems {
            runs: path("old"),
            tries: Some(path("new")),
            began: Some(1),
            ..Systems::of(&path("new"))
        };
        let newer = Need { serial: 2, ..need };
        let again = Act::Activate(newer.clone());
        assert_eq!(next(&newer, &systems), Some(again));
    }
}
