//! What a Mac does next toward its declared system: a pure function of the declaration, the
//! system's run, the host's newest switch, and the system the Mac runs.
//!
//! A switch installs the closure, publishes [`Switch`] with no result, so it is not tried again,
//! then does what `darwin-rebuild switch` does: sets the system profile and runs the system's
//! `activate`. It publishes the outcome once the activation ends. A round that finds the switch
//! under way, as a restart of the kernel during the activation leaves it, publishes its outcome
//! from the system the Mac runs.

use locket::Blob;
use locket::declaration::Declaration;
use locket::nix::{Run, State, Switch};

/// The output of a system's derivation that is the system.
const OUT: &str = "out";

/// What a round does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Nothing, until the log changes.
    Wait,
    /// Installs `closure` and switches to `system`.
    Switch {
        /// The system.
        system: String,
        /// Its closure, as [`locket::nix::CLOSURE`].
        closure: Blob,
    },
    /// Publishes the switch.
    Publish(Switch),
}

/// Returns what the Mac `host` does next, given the newest run of its system's derivation `run`,
/// its newest switch `switch`, and `current`, the store path of the system it runs.
pub(crate) fn next(
    declaration: &Declaration,
    host: &str,
    run: Option<&Run>,
    switch: Option<&Switch>,
    current: &str,
) -> Step {
    let Some(derivation) = declaration
        .hosts
        .get(host)
        .and_then(|host| host.system.as_ref())
    else {
        return Step::Wait;
    };
    let Some(Run {
        derivation: built,
        state: State::Built {
            outputs, closure, ..
        },
    }) = run
    else {
        return Step::Wait;
    };
    let Some(system) = outputs.get(OUT).filter(|_| *built == derivation.path) else {
        return Step::Wait;
    };
    let publish = |result| {
        Step::Publish(Switch {
            host: host.to_owned(),
            system: system.clone(),
            result: Some(result),
        })
    };
    match switch
        .filter(|switch| switch.system == *system)
        .map(|switch| &switch.result)
    {
        Some(Some(_)) => Step::Wait,
        _ if current == system => publish(Ok(())),
        None => Step::Switch {
            system: system.clone(),
            closure: closure.clone(),
        },
        Some(None) => publish(Err("activation did not complete".into())),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use locket::Hash;
    use locket::declaration::{Host, Platform};
    use locket::nix::Derivation;

    use super::*;

    const DRV: &str = "/nix/store/00000000000000000000000000000000-darwin-system-mac.drv";
    const NEW: &str = "/nix/store/11111111111111111111111111111111-darwin-system-mac";
    const OLD: &str = "/nix/store/22222222222222222222222222222222-darwin-system-mac";

    fn blob() -> Blob {
        Blob {
            hash: Hash([1; 32]),
            size: 1,
            media_type: locket::nix::CLOSURE.to_owned(),
        }
    }

    fn declaration() -> Declaration {
        let platform = Platform::Aarch64Darwin;
        let system = Derivation {
            path: DRV.into(),
            platform,
            closure: blob(),
        };
        let host = Host {
            id: [0; 32],
            platform,
            system: Some(system),
            machine: None,
        };
        Declaration {
            locket: "test".into(),
            hosts: BTreeMap::from([("mac".into(), host)]),
            components: BTreeMap::new(),
            issuers: Vec::new(),
        }
    }

    fn built() -> Run {
        let state = State::Built {
            outputs: BTreeMap::from([("out".into(), NEW.into())]),
            closure: blob(),
            nars: Vec::new(),
            component: None,
        };
        Run {
            derivation: DRV.into(),
            state,
        }
    }

    fn switch(result: Option<Result<(), String>>) -> Switch {
        Switch {
            host: "mac".into(),
            system: NEW.into(),
            result,
        }
    }

    fn step(switch: Option<Switch>, current: &str) -> Step {
        next(
            &declaration(),
            "mac",
            Some(&built()),
            switch.as_ref(),
            current,
        )
    }

    // A built system the Mac does not run is switched to; one it runs is published as running.
    #[test]
    fn built_system_is_switched_to() {
        assert_eq!(next(&declaration(), "mac", None, None, OLD), Step::Wait);
        assert_eq!(
            step(None, OLD),
            Step::Switch {
                system: NEW.into(),
                closure: blob()
            }
        );
        assert_eq!(step(None, NEW), Step::Publish(switch(Some(Ok(())))));
    }

    // A switch under way, which a restart left, is published from the system the Mac runs; a
    // switch with an outcome is not tried again.
    #[test]
    fn switch_under_way_is_settled_once() {
        assert_eq!(
            step(Some(switch(None)), NEW),
            Step::Publish(switch(Some(Ok(()))))
        );
        assert_eq!(
            step(Some(switch(None)), OLD),
            Step::Publish(switch(Some(Err("activation did not complete".into()))))
        );
        assert_eq!(
            step(Some(switch(Some(Err("exit 1".into())))), OLD),
            Step::Wait
        );
        assert_eq!(step(Some(switch(Some(Ok(())))), OLD), Step::Wait);
    }
}
