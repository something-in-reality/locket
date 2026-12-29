//! The app `switch`, which decides how each host comes to the system of its configuration.
//!
//! It handles `machine`, and publishes the next `step` of the host or the outcome, `switched`.

#[cfg(not(target_family = "wasm"))]
use locket_core::{Entry, Machine, Outcome, Running, Step, StepKind};
use locket_protocol::switch::{self, Action, next};

#[cfg(target_family = "wasm")]
use app::{Entry, Machine, Outcome, Running, Step, StepKind};

/// Returns the step and the outcome that follow from `machine`, an event at `position`.
#[must_use]
pub fn decide(machine: Machine, position: u64) -> (Option<Step>, Option<Outcome>) {
    let action = next(switch::Machine {
        entry: match machine.entry {
            Entry::Missing => switch::Entry::Missing,
            Entry::Stored => switch::Entry::Stored,
            Entry::Next => switch::Entry::Next,
            Entry::Failed => switch::Entry::Failed,
        },
        running: match machine.running {
            Running::Wanted => switch::Running::Wanted,
            Running::Switching => switch::Running::Switching,
            Running::Switchable => switch::Running::Switchable,
            Running::NeedsReboot => switch::Running::NeedsReboot,
            Running::InUse => switch::Running::InUse,
        },
        tried: machine.tried.map(|step| match step {
            StepKind::Copy => switch::Step::Copy,
            StepKind::Boot => switch::Step::Boot,
            StepKind::Switch => switch::Step::Switch,
            StepKind::Reboot => switch::Step::Reboot,
        }),
    });
    let failed = machine.error.map(Outcome::Failed);
    let (kind, outcome) = match action {
        Action::Wait => return (None, None),
        Action::Do(switch::Step::Copy) => (StepKind::Copy, failed),
        Action::Do(switch::Step::Boot) => (StepKind::Boot, failed),
        Action::Do(switch::Step::Switch) => (StepKind::Switch, failed),
        Action::Do(switch::Step::Reboot) => (StepKind::Reboot, failed.or(Some(Outcome::Pending))),
        Action::End(outcome) => {
            let outcome = match outcome {
                switch::Outcome::Switched => Outcome::Switched,
                switch::Outcome::Pending => Outcome::Pending,
                switch::Outcome::CameBack => Outcome::CameBack("the system did not start".into()),
                switch::Outcome::Failed => failed.unwrap_or_else(|| {
                    Outcome::Failed(
                        "the EFI variables name another boot entry: remove it with \
                         `bootctl set-preferred \"\"` and `bootctl set-default \"\"`"
                            .into(),
                    )
                }),
            };
            return (None, Some(outcome));
        }
    };
    (Some(Step { kind, machine: position }), outcome)
}

#[cfg(target_family = "wasm")]
#[expect(unsafe_code, reason = "wit-bindgen exports the functions of the component")]
mod app {
    wit_bindgen::generate!({
        path: ["../../wit/log.wit", "../../wit/events.wit"],
        inline: "
            package locket:switch;
            world switch {
                export locket:events/on-machine@1.0.0;
                import locket:events/step@1.0.0;
                import locket:events/switched@1.0.0;
            }
        ",
        generate_all,
        additional_derives: [PartialEq],
    });

    pub(crate) use exports::locket::events::on_machine::Machine;
    use exports::locket::events::on_machine::{Guest, Meta};
    pub(crate) use locket::events::{
        machine::{Entry, Running},
        step::{self, Step, StepKind},
        switched::{self, Outcome, Switched},
    };

    struct Switch;

    export!(Switch);

    impl Guest for Switch {
        async fn handle(event: Meta, value: Option<Machine>) {
            let Some(machine) = value else { return };
            let number = machine.number;
            let (step, outcome) = super::decide(machine, event.position);
            step::publish(&event.id, step);
            // Equal values are one event, as each event of an outcome is reported.
            let switched = outcome.map(|outcome| Switched { number, outcome });
            if switched.is_some() && switched::read(&event.id) != switched {
                switched::publish(&event.id, switched.as_ref());
            }
        }
    }
}
