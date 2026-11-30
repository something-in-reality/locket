//! [`Expression`]: a nix expression and its arguments, evaluated to a derivation or to a value.

use std::ffi::OsString;
use std::fmt;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::command::{nix, run};
use crate::derivation::{Derivation, Output};
use crate::error::Result;
use crate::store_path::StorePath;

/// The function `nix eval` applies to a derivation: its `.drv` and its output path.
const DERIVATION: &str =
    "derivation: { drv_path = derivation.drvPath; out_path = derivation.outPath; }";

/// A nix expression and the arguments nix calls it with, as `nix eval --expr` takes them.
///
/// Arguments carry data: nix receives each as a string value. One argument may arrive on standard
/// input, which carries a value of any size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expression {
    text: String,
    args: Vec<OsString>,
    stdin: Option<(String, Vec<u8>)>,
}

/// What `nix eval --json` prints of a derivation through [`DERIVATION`].
#[derive(Deserialize)]
struct Evaluated {
    drv_path: StorePath,
    out_path: StorePath,
}

impl Expression {
    /// Returns the expression `text`, with no arguments.
    #[must_use]
    pub fn new(text: &str) -> Self {
        Expression {
            text: text.to_owned(),
            args: Vec::new(),
            stdin: None,
        }
    }

    /// Passes `value` as the string argument `name`, as `--argstr` does.
    #[must_use]
    pub fn argstr(mut self, name: &str, value: impl fmt::Display) -> Self {
        self.args
            .extend(["--argstr".into(), name.into(), value.to_string().into()]);
        self
    }

    /// Passes `value` on standard input as the string argument `name`, as `--arg-from-stdin`
    /// does, in place of any argument passed this way before.
    #[must_use]
    pub fn arg_from_stdin(mut self, name: &str, value: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some((name.to_owned(), value.into()));
        self
    }

    /// Calls the expression with its arguments, evaluates its attribute `attribute`, a
    /// derivation, and returns it, written into the store.
    ///
    /// Evaluation refuses import-from-derivation, so it builds nothing.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) and [`Error::Exit`](crate::Error::Exit) when nix fails,
    /// and [`Error::Json`](crate::Error::Json) when it answers in another shape.
    pub async fn evaluate<T: Output>(&self, attribute: &str) -> Result<Derivation<T>> {
        let mut command = nix();
        command
            .args(["eval", "--json"])
            .args(["--option", "allow-import-from-derivation", "false"])
            .args(["--expr", &self.text])
            .args(&self.args);
        let stdin = match &self.stdin {
            Some((name, value)) => {
                command.args(["--arg-from-stdin", name]);
                value.as_slice()
            }
            None => &[],
        };
        command.arg(attribute).args(["--apply", DERIVATION]);
        let Evaluated { drv_path, out_path } = run(&mut command, stdin).await?.json()?;
        Ok(Derivation::new(drv_path, out_path))
    }

    /// Calls the expression with its arguments and returns the value of its attribute
    /// `attribute`, as `nix eval --json` prints it.
    ///
    /// The evaluation reads files outside the store, as `--impure` allows, against the store
    /// `dummy://`, which holds nothing and takes nothing: it reads no daemon and writes no store
    /// path.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) and [`Error::Exit`](crate::Error::Exit) when nix fails,
    /// and [`Error::Json`](crate::Error::Json) when the value is of another shape than `T`.
    pub async fn value<T: DeserializeOwned>(&self, attribute: &str) -> Result<T> {
        let mut command = nix();
        command
            .args(["eval", "--json", "--impure", "--store", "dummy://"])
            .args(["--expr", &self.text])
            .args(&self.args);
        let stdin = match &self.stdin {
            Some((name, value)) => {
                command.args(["--arg-from-stdin", name]);
                value.as_slice()
            }
            None => &[],
        };
        command.arg(attribute);
        run(&mut command, stdin).await?.json()
    }
}
