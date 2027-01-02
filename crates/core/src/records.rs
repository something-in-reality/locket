//! The event types of the core. They are generated from `wit/events.wit`.

use crate::Record;

pub use wit::locket::events::{
    machine::Entry, machine::Running, step::StepKind, switched::Outcome,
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
    ($($module:ident::$record:ident = $ty:literal,)*) => {$(
        pub use wit::locket::events::$module::$record;

        impl Record for $record {
            const TYPE: &'static str = $ty;
        }
    )*};
}

records! {
    address::Address = "address@1",
    answer::Answer = "answer@1",
    command::Command = "command@1",
    connected::Connected = "connected@1",
    failed::Failed = "failed@1",
    failed_unit::FailedUnit = "failed-unit@1",
    handled::Handled = "handled@1",
    machine::Machine = "machine@1",
    output::Output = "output@1",
    request::Request = "request@1",
    saved::Saved = "saved@1",
    step::Step = "step@1",
    switched::Switched = "switched@1",
}
