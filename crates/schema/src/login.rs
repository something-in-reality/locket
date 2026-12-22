//! The call that gets a user into a host, [`Run`] of `locket:login/login`, which the native component
//! [`native::LOGIN`](crate::native::LOGIN) answers on every host.
//!
//! A [`Run`] carries two streams, what is typed and each [`Size`] that its screen takes after the
//! first, and its answer three: the program's output, its errors, and how it ended, an [`Exit`]. A
//! value on a stream is one chunk of it.
//!
//! [`Exit`]: crate::kernel::Exit

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

include!(concat!(env!("OUT_DIR"), "/login/login.rs"));

/// How large a terminal is, in characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Size {
    /// The characters of a line.
    pub columns: u16,
    /// The lines.
    pub rows: u16,
}

/// A terminal for a program to run on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Screen {
    /// What it understands, as `TERM` names it.
    pub kind: String,
    /// Its size as the program starts.
    pub size: Size,
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schema_hashes_are_pinned() {
        expect![[r#"
            Run cbce97f6b2b65b23
            Screen bbee6fc4f7f893d0
            Size 2cafa71f25e90410
        "#]]
        .assert_eq(&schemas!(Run, Screen, Size));
    }
}
