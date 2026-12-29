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
    /// The last step that has ended without an error since the daemon has the configuration.
    pub tried: Option<Step>,
}

/// The wanted system in the store and the boot loader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// The host does not have it, or not its secrets.
    Missing,
    /// The host has it, and the next boot starts another system.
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
    /// A switch, which has not ended.
    Switching,
    /// Another system, or a part of the wanted one. The host can switch without a reboot.
    Switchable,
    /// A system that only a reboot replaces. Nobody is logged in.
    NeedsReboot,
    /// A system that only a reboot replaces. A user is logged in.
    InUse,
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
    match (machine.entry, machine.running) {
        (_, Running::Switching) => Action::Wait,
        (Entry::Failed, _) => Action::End(Outcome::CameBack),
        (Entry::Missing, _) => Action::Do(Step::Copy),
        (Entry::Stored, _) => once(machine, Step::Boot),
        (Entry::Next, Running::Wanted) => Action::End(Outcome::Switched),
        (Entry::Next, Running::Switchable) => once(machine, Step::Switch),
        (Entry::Next, Running::NeedsReboot) => Action::Do(Step::Reboot),
        (Entry::Next, Running::InUse) => Action::End(Outcome::Pending),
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
        let (entry, running) = match step {
            Step::Copy => (Entry::Stored, machine.running),
            Step::Boot => (Entry::Next, machine.running),
            Step::Switch | Step::Reboot => (machine.entry, Running::Wanted),
        };
        Machine { entry, running, tried: Some(step) }
    }

    #[test]
    fn every_host_comes_to_an_outcome() {
        for entry in [Entry::Missing, Entry::Stored, Entry::Next, Entry::Failed] {
            for running in
                [Running::Wanted, Running::Switchable, Running::NeedsReboot, Running::InUse]
            {
                let mut machine = Machine { entry, running, tried: None };
                let expected = match (entry, running) {
                    (Entry::Failed, _) => Outcome::CameBack,
                    (_, Running::InUse) => Outcome::Pending,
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
