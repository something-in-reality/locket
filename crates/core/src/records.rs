//! The event types of the core. They are generated from `wit/events.wit`.

use crate::Record;

pub use wit::locket::events::{
    address::Address,
    answer::Answer,
    command::Command,
    connected::Connected,
    failed::Failed,
    failed_unit::FailedUnit,
    handled::Handled,
    machine::{Entry, Machine, Running},
    output::Output,
    request::Request,
    saved::Saved,
    step::{Step, StepKind},
    switched::{Outcome, Switched},
};

#[expect(
    clippy::same_length_and_capacity,
    clippy::unsafe_derive_deserialize,
    reason = "wit-bindgen generates the code"
)]
mod wit {
    wit_bindgen::generate!({
        path: ["../../wit/log.wit", "../../wit/events.wit"],
        inline: "
            package locket:core;
            world records {
                import locket:events/address@1.0.0;
                import locket:events/answer@1.0.0;
                import locket:events/command@1.0.0;
                import locket:events/connected@1.0.0;
                import locket:events/failed@1.0.0;
                import locket:events/failed-unit@1.0.0;
                import locket:events/handled@1.0.0;
                import locket:events/machine@1.0.0;
                import locket:events/output@1.0.0;
                import locket:events/request@1.0.0;
                import locket:events/saved@1.0.0;
                import locket:events/step@1.0.0;
                import locket:events/switched@1.0.0;
            }
        ",
        with: { "locket:log/blob@0.7.0": crate::encoding },
        generate_all,
        generate_unused_types: true,
        additional_derives: [PartialEq, Eq, serde::Serialize, serde::Deserialize],
    });
}

impl Record for Address {
    const TYPE: &'static str = "address@1";
}

impl Record for Answer {
    const TYPE: &'static str = "answer@1";
}

impl Record for Command {
    const TYPE: &'static str = "command@1";
}

impl Record for Connected {
    const TYPE: &'static str = "connected@1";
}

impl Record for Failed {
    const TYPE: &'static str = "failed@1";
}

impl Record for FailedUnit {
    const TYPE: &'static str = "failed-unit@1";
}

impl Record for Handled {
    const TYPE: &'static str = "handled@1";
}

impl Record for Machine {
    const TYPE: &'static str = "machine@1";
}

impl Record for Output {
    const TYPE: &'static str = "output@1";
}

impl Record for Request {
    const TYPE: &'static str = "request@1";
}

impl Record for Saved {
    const TYPE: &'static str = "saved@1";
}

impl Record for Step {
    const TYPE: &'static str = "step@1";
}

impl Record for Switched {
    const TYPE: &'static str = "switched@1";
}
