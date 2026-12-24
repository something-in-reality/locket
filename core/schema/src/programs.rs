//! The calls that run a program on a host ([`Run`], as `root`) and get a user into one ([`Login`]).
//!
//! The body of a [`Run`] is the program's input, and each chunk of that of a [`Login`] an
//! [`Input`]. Each chunk of the answer to either is an [`Output`], the last one
//! [`Output::Ended`].

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::kernel::Exit;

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

/// What a program writes, and then how it ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(
    feature = "wasmtime",
    derive(
        wasmtime::component::ComponentType,
        wasmtime::component::Lift,
        wasmtime::component::Lower
    ),
    component(variant)
)]
pub enum Output {
    #[cfg_attr(feature = "wasmtime", component(name = "stdout"))]
    Stdout(Vec<u8>),
    #[cfg_attr(feature = "wasmtime", component(name = "stderr"))]
    Stderr(Vec<u8>),
    #[cfg_attr(feature = "wasmtime", component(name = "ended"))]
    Ended(Exit),
}

/// What a user does at their end of a login.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Input {
    Bytes(Vec<u8>),
    Resize(Size),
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
            Output 9ff2edbf36eb01c0
            Input 70ed317a4556a929
        "#]]
        .assert_eq(&schemas!(Run, Login, Command, Screen, Size, Output, Input));
    }
}
