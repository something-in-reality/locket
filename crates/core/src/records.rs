//! The event types of the core. They are generated from `wit/events.wit`.

use crate::Record;

pub use wit::locket::events::{
    address::Address,
    answer::Answer,
    connected::Connected,
    failed::Failed,
    failed_unit::FailedUnit,
    handled::Handled,
    request::Request,
    switched::{Outcome, Switched},
};

#[expect(clippy::unsafe_derive_deserialize, reason = "the unsafe methods are those of wit-bindgen")]
mod wit {
    wit_bindgen::generate!({
        path: ["../../wit/log.wit", "../../wit/events.wit"],
        inline: "
            package locket:core;
            world records {
                import locket:events/address@1.0.0;
                import locket:events/answer@1.0.0;
                import locket:events/connected@1.0.0;
                import locket:events/failed@1.0.0;
                import locket:events/failed-unit@1.0.0;
                import locket:events/handled@1.0.0;
                import locket:events/request@1.0.0;
                import locket:events/switched@1.0.0;
            }
        ",
        with: { "locket:log/blob@0.6.0": crate::encoding },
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

impl Record for Request {
    const TYPE: &'static str = "request@1";
}

impl Record for Switched {
    const TYPE: &'static str = "switched@1";
}
