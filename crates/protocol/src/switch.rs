//! How a host comes to the system of its configuration.
//!
//! The host publishes a [`Machine`] whenever it changes. [`next`] decides what follows.

/// A host, compared with the system of its configuration, the *wanted* system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Machine {
    /// The wanted system in the store and the boot loader.
    pub entry: Entry,
    /// What runs.
    pub running: Running,
    /// What a reboot or a switch would interrupt.
    pub activity: Activity,
    /// The last of the steps [`Boot`](Step::Boot) and [`Switch`](Step::Switch) that has ended since
    /// the configuration was published.
    pub tried: Option<Step>,
}

/// The wanted system in the store and the boot loader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// The store does not have it.
    Missing,
    /// The store has it, and the next boot starts another system.
    Stored,
    /// The next boot starts it.
    Next,
    /// It did not start: its boot entry has no attempt left.
    Failed,
}

/// What runs, compared with the wanted system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Running {
    /// The wanted system, complete, and with the kernel that it was built with.
    Wanted,
    /// Another system, or a part of the wanted one. The host can switch without a reboot.
    Switchable,
    /// A system that only a reboot replaces.
    NeedsReboot,
}

/// What a reboot or a switch would interrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// Nothing.
    Idle,
    /// The session of a user.
    InUse,
    /// A switch.
    Switching,
}

/// An effect on the host. It does not name the system, which is that of the signed configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Copies the system to the store.
    Copy,
    /// Makes it the system of the next boot.
    Boot,
    /// Switches to it.
    Switch,
    /// Reboots.
    Reboot,
}

/// What the host has come to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It runs the wanted system.
    Switched,
    /// It reboots as soon as nobody is logged in.
    Pending,
    /// A step has had no effect.
    Failed,
    /// The wanted system did not start.
    CameBack,
}

/// What follows from a [`Machine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Nothing, until the machine changes.
    Wait,
    /// The host performs a step.
    Do(Step),
    /// The host has come to an outcome, which holds until the machine changes.
    End(Outcome),
}

/// Returns what follows from `machine`.
#[must_use]
pub fn next(machine: Machine) -> Action {
    match (machine.activity, machine.entry, machine.running) {
        (Activity::Switching, _, _) => Action::Wait,
        (_, Entry::Failed, _) => Action::End(Outcome::CameBack),
        (_, Entry::Missing, _) => Action::Do(Step::Copy),
        (_, Entry::Stored, _) => once(machine, Step::Boot),
        (_, Entry::Next, Running::Wanted) => Action::End(Outcome::Switched),
        (_, Entry::Next, Running::Switchable) => once(machine, Step::Switch),
        (Activity::InUse, Entry::Next, Running::NeedsReboot) => Action::End(Outcome::Pending),
        (Activity::Idle, Entry::Next, Running::NeedsReboot) => Action::Do(Step::Reboot),
    }
}

/// Performs a step, unless it has had no effect.
fn once(machine: Machine, step: Step) -> Action {
    if machine.tried == Some(step) { Action::End(Outcome::Failed) } else { Action::Do(step) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the machine after a step that succeeds.
    fn after(machine: Machine, step: Step) -> Machine {
        match step {
            Step::Copy => Machine { entry: Entry::Stored, ..machine },
            Step::Boot => Machine { entry: Entry::Next, tried: Some(step), ..machine },
            Step::Switch | Step::Reboot => {
                Machine { running: Running::Wanted, tried: Some(step), ..machine }
            }
        }
    }

    #[test]
    fn every_host_comes_to_an_outcome() {
        for entry in [Entry::Missing, Entry::Stored, Entry::Next, Entry::Failed] {
            for running in [Running::Wanted, Running::Switchable, Running::NeedsReboot] {
                for activity in [Activity::Idle, Activity::InUse] {
                    let mut machine = Machine { entry, running, activity, tried: None };
                    let expected = match (entry, running, activity) {
                        (Entry::Failed, ..) => Outcome::CameBack,
                        (_, Running::NeedsReboot, Activity::InUse) => Outcome::Pending,
                        _ => Outcome::Switched,
                    };
                    let mut steps = 0;
                    while let Action::Do(step) = next(machine) {
                        machine = after(machine, step);
                        steps += 1;
                    }
                    assert_eq!(next(machine), Action::End(expected), "{machine:?}");
                    assert!(steps <= 3);
                }
            }
        }
    }
}
