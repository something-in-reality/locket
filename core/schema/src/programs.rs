//! The calls of the native component [`native::UNSAFE`](crate::native::UNSAFE), which every host
//! answers: [`Run`] of `locket:programs/unsafe`, which runs a program as `root`, and [`Login`] of
//! `locket:programs/login`, which gets a user into the host.
//!
//! A [`Run`] carries one stream, the program's input. A [`Login`] carries two, what is typed and each
//! [`Size`] that its screen takes after the first. The answer to either carries three: the program's
//! output, its errors, and how it ended, an [`Exit`]. A value on a stream is one chunk of it.
//!
//! [`Exit`]: crate::kernel::Exit

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

include!(concat!(env!("OUT_DIR"), "/programs/unsafe.rs"));
include!(concat!(env!("OUT_DIR"), "/programs/login.rs"));

/// What the name of each login's unit begins with, on a host that runs systemd. How a program that a
/// user runs ends is told to that user, and is no failure of the host.
pub const LOGIN: &str = "locket-login-";

/// A program to run, and how.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Command {
    /// The program, found on the host's path.
    pub program: String,
    /// Its arguments, after its name.
    pub arguments: Vec<String>,
    /// Its environment, each a variable's name and value.
    pub environment: Vec<(String, String)>,
    /// The directory it runs in, or `None` for the one of the program that runs it.
    pub directory: Option<String>,
}

impl Command {
    /// Returns a command that runs `program` with `arguments`, an empty environment and no
    /// directory of its own.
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
            Run 57739acdccbce67a
            Login cbce97f6b2b65b23
            Command 7d26d46546384730
            Screen bbee6fc4f7f893d0
            Size 2cafa71f25e90410
        "#]]
        .assert_eq(&schemas!(Run, Login, Command, Screen, Size));
    }
}
