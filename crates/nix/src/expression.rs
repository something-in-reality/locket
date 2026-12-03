//! [`Expression`], a nix expression and its arguments.

use std::ffi::OsString;
use std::fmt;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::command::{nix, run};
use crate::derivation::{Derivation, Output};
use crate::error::Result;
use crate::platform::Platform;
use crate::store_path::StorePath;

/// The function `nix eval` applies to a derivation to print its `.drv` and output paths.
const DERIVATION: &str =
    "derivation: { drv_path = derivation.drvPath; out_path = derivation.outPath; }";

/// A nix expression and the arguments nix calls it with, as `nix eval --expr` takes them.
///
/// Each argument is a string. One argument may be passed on standard input, which carries a value
/// of any size.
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

/// The function `nix eval` applies to an installable's derivation to print its `.drv` and output
/// paths and the platform it builds on.
const INSTALLABLE: &str = "derivation: { drv_path = derivation.drvPath; out_path = \
                           derivation.outPath; system = derivation.system; }";

/// What `nix eval --json` prints of an installable through [`INSTALLABLE`].
#[derive(Deserialize)]
struct Installable {
    drv_path: StorePath,
    out_path: StorePath,
    system: String,
}

/// Evaluates `installable`, as `nix build` names one (`.#checks.aarch64-linux.tests`), to its
/// derivation, written to the store, and the platform it builds on.
///
/// # Errors
///
/// [`Error::Io`](crate::Error::Io) or [`Error::Exit`](crate::Error::Exit) if nix fails,
/// [`Error::Json`](crate::Error::Json) if the installable is not a derivation, and the error of
/// a platform locket does not build for.
pub async fn installable<T: Output>(installable: &str) -> Result<(Derivation<T>, Platform)> {
    let mut command = nix();
    command
        .args(["eval", "--json", installable])
        .args(["--apply", INSTALLABLE]);
    let Installable {
        drv_path,
        out_path,
        system,
    } = run(&mut command, &[]).await?.json()?;
    Ok((Derivation::new(drv_path, out_path), system.parse()?))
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
    /// does, replacing any argument passed this way before.
    #[must_use]
    pub fn arg_from_stdin(mut self, name: &str, value: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some((name.to_owned(), value.into()));
        self
    }

    /// Evaluates the derivation at `attribute` of the expression called with its arguments.
    ///
    /// Import-from-derivation is refused, so evaluation builds nothing.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) or [`Error::Exit`](crate::Error::Exit) if nix fails, and
    /// [`Error::Json`](crate::Error::Json) if nix prints other than a derivation's paths.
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

    /// Returns the value at `attribute` of the expression called with its arguments, as
    /// `nix eval --json` prints it.
    ///
    /// Evaluation is `--impure`: it reads files outside the store, and a locked flake's inputs
    /// from the store.
    ///
    /// # Errors
    ///
    /// [`Error::Io`](crate::Error::Io) or [`Error::Exit`](crate::Error::Exit) if nix fails, and
    /// [`Error::Json`](crate::Error::Json) if the value is not a `T`.
    pub async fn value<T: DeserializeOwned>(&self, attribute: &str) -> Result<T> {
        let mut command = nix();
        command
            .args(["eval", "--json", "--impure"])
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
