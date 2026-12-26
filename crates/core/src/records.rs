//! The event types of the core. Those that an app can handle are generated from `wit/events.wit`.

use serde::{Deserialize, Serialize};

use crate::{Position, Record};

pub use wit::locket::events::{
    answer::Answer,
    connected::Connected,
    failed::Failed,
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
                import locket:events/answer@1.0.0;
                import locket:events/connected@1.0.0;
                import locket:events/failed@1.0.0;
                import locket:events/request@1.0.0;
                import locket:events/switched@1.0.0;
            }
        ",
        generate_all,
        generate_unused_types: true,
        additional_derives: [PartialEq, Eq, serde::Serialize, serde::Deserialize],
    });
}

/// The position up to which an app has handled the log. The id is the name of the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handled {
    /// The position of the last event that the app has handled.
    pub position: Position,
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

impl Record for Handled {
    const TYPE: &'static str = "handled@1";
}

impl Record for Request {
    const TYPE: &'static str = "request@1";
}

impl Record for Switched {
    const TYPE: &'static str = "switched@1";
}
