//! The calls that run a program on a host ([`Run`], as `root`) and get a user into one ([`Login`]).
//!
//! A [`Run`] carries one stream, the program's input. A [`Login`] carries two: what is typed, and
//! each [`Size`] that its screen takes after the first. The answer to either carries three: the
//! output, the errors, and how the program ended, an [`Exit`](crate::kernel::Exit).

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

include!(concat!(env!("OUT_DIR"), "/programs/unsafe.rs"));
include!(concat!(env!("OUT_DIR"), "/programs/login.rs"));

/// What the name of a login's unit begins with.
pub const LOGIN: &str = "locket-login-";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Command {
    /// Found on the host's path.
    pub program: String,
    pub arguments: Vec<String>,
    pub environment: Vec<(String, String)>,
    /// `None` for the directory of the program that runs it.
    pub directory: Option<String>,
}

impl Command {
    pub fn new(
        program: impl Into<String>,
        arguments: impl IntoIterator<Item = impl Into<String>>,
    ) -> Command {
        Command {
            program: program.into(),
            arguments: arguments.into_iter().map(Into::into).collect(),
            environment: Vec::new(),
            directory: None,
        }
    }
}

/// In characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
}

/// A terminal for a program to run on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Screen {
    /// What it understands, as `TERM` names it.
    pub kind: String,
    pub size: Size,
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schema_hashes_are_pinned() {
        expect![[r#"
            Run 57739acdccbce67a
            Login cbce97f6b2b65b23
            Command 7d26d46546384730
            Screen bbee6fc4f7f893d0
            Size 2cafa71f25e90410
        "#]]
        .assert_eq(&schemas!(Run, Login, Command, Screen, Size));
    }
}
