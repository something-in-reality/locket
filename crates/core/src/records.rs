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

macro_rules! records {
    ($($record:ident = $ty:literal,)*) => {
        $(impl Record for $record {
            const TYPE: &'static str = $ty;
        })*
    };
}

records! {
    Address = "address@1",
    Answer = "answer@1",
    Command = "command@1",
    Connected = "connected@1",
    Failed = "failed@1",
    FailedUnit = "failed-unit@1",
    Handled = "handled@1",
    Machine = "machine@1",
    Output = "output@1",
    Request = "request@1",
    Saved = "saved@1",
    Step = "step@1",
    Switched = "switched@1",
}
