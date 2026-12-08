//! What a NixOS host does next toward its declared system: a pure function of the declaration,
//! the system's run, the host's newest switch, and what the host runs.
//!
//! A switch is a trial, in systemd's own units:
//!
//! 1. The closure is installed, and [`Switch`] published with no result: the switch is under
//!    way, and is not tried again.
//! 2. The transient timer [`TRIAL`] is started: after [`CONFIRM`] its service activates the
//!    system the profile names, which the trial leaves as it was, so a switch not confirmed
//!    reverts, as a reboot during the trial does.
//! 3. The system is activated with `switch-to-configuration test` in the transient unit
//!    [`ACTIVATION`], which a restart of the kernel leaves running.
//! 4. A round that reads the log while the host runs the system confirms it: it sets the profile,
//!    installs the boot entry, stops the timer, and publishes the switch's success.
//!
//! An activation that fails reverts at once. A round that finds the switch under way and the
//! host running another system, with no trial pending, publishes why it reverted.

use std::collections::BTreeMap;
use std::time::Duration;

use locket::Blob;
use locket::declaration::Declaration;
use locket::nix::{Run, State, Switch};

/// The transient unit of a trial: its timer, and the service the timer starts, which reverts.
pub(crate) const TRIAL: &str = "locket-trial";

/// The transient unit that activates a system on trial.
pub(crate) const ACTIVATION: &str = "locket-switch";

/// How long a trial waits for its confirmation before it reverts.
pub(crate) const CONFIRM: Duration = Duration::from_mins(10);

/// The output of a system's derivation that is the system.
const OUT: &str = "out";

/// The state of a systemd unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unit {
    /// Not running: inactive, or not loaded.
    Inactive,
    /// Running, starting or stopping; a timer waiting to elapse.
    Active,
    /// Failed, with systemd's result: `exit-code`, `signal`, `timeout`.
    Failed(String),
}

/// What the host runs, as a round reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Observed {
    /// The store path of the system the host runs.
    pub(crate) current: String,
    /// The store path of the system the profile names, which the host boots.
    pub(crate) profile: String,
    /// The trial's timer.
    pub(crate) timer: Unit,
    /// The trial's service, which reverts.
    pub(crate) revert: Unit,
    /// The unit that activates the system on trial.
    pub(crate) activation: Unit,
}

/// What a round does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Nothing, until the log changes.
    Wait,
    /// Nothing yet: a unit is changing the host, which a later round reads again.
    Poll,
    /// Installs `closure` and tries `system`.
    Try {
        /// The system.
        system: String,
        /// Its closure, as [`locket::nix::CLOSURE`].
        closure: Blob,
    },
    /// Confirms `system`, which the host runs on trial.
    Confirm {
        /// The system.
        system: String,
    },
    /// Reverts now, to the system the profile names.
    Revert,
    /// Publishes the switch.
    Publish(Switch),
}

/// Returns what the NixOS host `host` does next, given the newest run of its system's derivation
/// `run`, its newest switch `switch`, and what it runs.
pub(crate) fn next(
    declaration: &Declaration,
    host: &str,
    run: Option<&Run>,
    switch: Option<&Switch>,
    observed: &Observed,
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
    if observed.activation == Unit::Active || observed.revert == Unit::Active {
        return Step::Poll;
    }
    let publish = |result| {
        Step::Publish(Switch {
            host: host.to_owned(),
            system: system.clone(),
            result: Some(result),
        })
    };
    let running = observed.current == *system;
    let pending = observed.timer == Unit::Active;
    match switch
        .filter(|switch| switch.system == *system)
        .map(|switch| &switch.result)
    {
        Some(Some(_)) => Step::Wait,
        None if running => publish(Ok(())),
        None if pending => Step::Poll,
        None => Step::Try {
            system: system.clone(),
            closure: closure.clone(),
        },
        Some(None) => match (&observed.activation, pending) {
            (Unit::Failed(_), true) => Step::Revert,
            (Unit::Failed(result), false) => publish(Err(format!("activation failed: {result}"))),
            (_, true) if running => Step::Confirm {
                system: system.clone(),
            },
            (_, true) => Step::Poll,
            (_, false) if running && observed.profile == *system => publish(Ok(())),
            (_, false) if running => publish(Err("trial ended unconfirmed".into())),
            (_, false) => publish(Err(format!(
                "not confirmed within {}s; reverted",
                CONFIRM.as_secs()
            ))),
        },
    }
}

/// Returns the state of each unit `systemctl show --property=Id,ActiveState,Result` describes in
/// `shown`, by its name.
pub(crate) fn units(shown: &str) -> BTreeMap<String, Unit> {
    let mut units = BTreeMap::new();
    for block in shown.split("\n\n") {
        let property = |name: &str| {
            block
                .lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
        };
        let Some(id) = property("Id") else {
            continue;
        };
        let unit = match property("ActiveState").unwrap_or_default() {
            "active" | "activating" | "deactivating" | "reloading" | "refreshing" => Unit::Active,
            "failed" => Unit::Failed(property("Result").unwrap_or_default().to_owned()),
            _ => Unit::Inactive,
        };
        units.insert(id.to_owned(), unit);
    }
    units
}

#[cfg(test)]
mod tests {
    use locket::declaration::{Host, Platform};
    use locket::nix::Derivation;
    use locket::{Blob, Hash};

    use super::*;

    const DRV: &str = "/nix/store/00000000000000000000000000000000-nixos-system-york.drv";
    const NEW: &str = "/nix/store/11111111111111111111111111111111-nixos-system-york";
    const OLD: &str = "/nix/store/22222222222222222222222222222222-nixos-system-york";

    fn blob() -> Blob {
        Blob {
            hash: Hash([1; 32]),
            size: 1,
            media_type: locket::nix::CLOSURE.to_owned(),
        }
    }

    fn declaration() -> Declaration {
        let system = Derivation {
            path: DRV.into(),
            platform: Platform::X86_64Linux,
            closure: blob(),
        };
        let host = Host {
            id: [0; 32],
            platform: Platform::X86_64Linux,
            system: Some(system),
            machine: None,
        };
        Declaration {
            locket: "test".into(),
            hosts: BTreeMap::from([("york".into(), host)]),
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
            host: "york".into(),
            system: NEW.into(),
            result,
        }
    }

    /// Returns a host that runs and boots `OLD`, every unit inactive.
    fn old() -> Observed {
        Observed {
            current: OLD.into(),
            profile: OLD.into(),
            timer: Unit::Inactive,
            revert: Unit::Inactive,
            activation: Unit::Inactive,
        }
    }

    fn step(switch: Option<Switch>, observed: Observed) -> Step {
        next(
            &declaration(),
            "york",
            Some(&built()),
            switch.as_ref(),
            &observed,
        )
    }

    // A system not yet built, or built for another derivation, waits; a built one is tried.
    #[test]
    fn built_system_is_tried() {
        assert_eq!(next(&declaration(), "york", None, None, &old()), Step::Wait);
        let other = Run {
            derivation: "/nix/store/other.drv".into(),
            ..built()
        };
        assert_eq!(
            next(&declaration(), "york", Some(&other), None, &old()),
            Step::Wait
        );
        assert_eq!(
            next(&declaration(), "leeds", Some(&built()), None, &old()),
            Step::Wait
        );
        assert_eq!(
            step(None, old()),
            Step::Try {
                system: NEW.into(),
                closure: blob()
            }
        );
        let earlier = Switch {
            system: OLD.into(),
            ..switch(Some(Ok(())))
        };
        assert_eq!(
            step(Some(earlier), old()),
            Step::Try {
                system: NEW.into(),
                closure: blob()
            }
        );
    }

    // A trial pending while the host runs the system is confirmed; while it runs another, the
    // round polls.
    #[test]
    fn running_system_on_trial_is_confirmed() {
        let on_trial = Observed {
            current: NEW.into(),
            timer: Unit::Active,
            ..old()
        };
        assert_eq!(
            step(Some(switch(None)), on_trial),
            Step::Confirm { system: NEW.into() }
        );
        let activating = Observed {
            timer: Unit::Active,
            ..old()
        };
        assert_eq!(step(Some(switch(None)), activating.clone()), Step::Poll);
        let running = Observed {
            activation: Unit::Active,
            ..activating
        };
        assert_eq!(step(Some(switch(None)), running), Step::Poll);
    }

    // A failed activation reverts at once, then publishes why.
    #[test]
    fn failed_activation_reverts() {
        let failed = Observed {
            current: NEW.into(),
            timer: Unit::Active,
            activation: Unit::Failed("exit-code".into()),
            ..old()
        };
        assert_eq!(step(Some(switch(None)), failed.clone()), Step::Revert);
        let reverting = Observed {
            revert: Unit::Active,
            ..failed.clone()
        };
        assert_eq!(step(Some(switch(None)), reverting), Step::Poll);
        let reverted = Observed {
            current: OLD.into(),
            timer: Unit::Inactive,
            ..failed
        };
        assert_eq!(
            step(Some(switch(None)), reverted),
            Step::Publish(switch(Some(Err("activation failed: exit-code".into()))))
        );
    }

    // A switch under way whose trial ended: committed, it succeeded; reverted, or not, it failed.
    #[test]
    fn ended_trial_publishes_its_outcome() {
        let committed = Observed {
            current: NEW.into(),
            profile: NEW.into(),
            ..old()
        };
        assert_eq!(
            step(Some(switch(None)), committed),
            Step::Publish(switch(Some(Ok(()))))
        );
        assert_eq!(
            step(Some(switch(None)), old()),
            Step::Publish(switch(Some(Err(
                "not confirmed within 600s; reverted".into()
            ))))
        );
        let stuck = Observed {
            current: NEW.into(),
            ..old()
        };
        assert_eq!(
            step(Some(switch(None)), stuck),
            Step::Publish(switch(Some(Err("trial ended unconfirmed".into()))))
        );
    }

    // A switch with an outcome is not tried again; a host that runs the system with no switch
    // of it publishes that it does.
    #[test]
    fn decided_switch_is_not_tried_again() {
        assert_eq!(
            step(Some(switch(Some(Err("reverted".into())))), old()),
            Step::Wait
        );
        assert_eq!(step(Some(switch(Some(Ok(())))), old()), Step::Wait);
        let running = Observed {
            current: NEW.into(),
            ..old()
        };
        assert_eq!(step(None, running), Step::Publish(switch(Some(Ok(())))));
        let pending = Observed {
            timer: Unit::Active,
            ..old()
        };
        assert_eq!(step(None, pending), Step::Poll);
    }

    // Each unit `systemctl show` describes reads by its name.
    #[test]
    fn units_read_from_systemctl_show() {
        let shown = "Id=locket-trial.timer\nActiveState=active\nResult=success\n\n\
                     Id=locket-trial.service\nActiveState=inactive\nResult=success\n\n\
                     Id=locket-switch.service\nActiveState=failed\nResult=exit-code\n";
        assert_eq!(
            units(shown),
            BTreeMap::from([
                (
                    "locket-switch.service".into(),
                    Unit::Failed("exit-code".into())
                ),
                ("locket-trial.service".into(), Unit::Inactive),
                ("locket-trial.timer".into(), Unit::Active),
            ])
        );
    }
}
