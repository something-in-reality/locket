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
/// restarted by it, and learns from what the Mac runs how it ended.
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

/// Returns the state of the job that `launchctl print` describes. It is active from when it has a
/// process, which is before launchd says that it is running.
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
    use locket::schema::declaration::{Declaration, System};
    use locket::schema::test::path;

    use super::*;

    #[test]
    fn a_trial_that_restarted_the_component_ends_as_the_mac_says() {
        let need = Need {
            system: System {
                path: path("new"),
                derivation: path("new.drv"),
            },
            thing: "derivation laptop".to_owned(),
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
                refused: None,
            };
            assert_eq!(next(&need, &systems), Some(expected), "{systems:?}");
        }
    }
}
