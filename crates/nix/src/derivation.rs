//! [`Derivation`]: an evaluated derivation, typed by its [`Output`], and the build that realises it.

use std::marker::PhantomData;
use std::path::Path;

use crate::command::{nix, run};
use crate::error::Error;
use crate::store_path::StorePath;

/// What building a derivation produces, constructed from the store path nix built.
///
/// [`Derivation::build`] is the one caller in the crate: it builds the output, then constructs the
/// value from its path. A type reads what the build left at that path, such as a description of
/// the files it holds, and refuses a path that lacks it.
pub trait Output: Sized {
    /// What constructing the output refuses, which holds nix's own refusals.
    type Error: From<Error>;

    /// Returns the output nix built at `out_path`.
    ///
    /// # Errors
    ///
    /// The type's own refusal of what it finds at `out_path`.
    fn from_out_path(out_path: StorePath) -> Result<Self, Self::Error>;
}

/// A derivation, evaluated and written into the store: its `.drv` file, and the store path its
/// `out` output builds, which identifies the output before it is built.
///
/// [`Expression::evaluate`](crate::Expression::evaluate) returns one, and [`Derivation::build`]
/// realises it into a `T`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Derivation<T> {
    drv_path: StorePath,
    out_path: StorePath,
    output: PhantomData<fn() -> T>,
}

impl<T: Output> Derivation<T> {
    /// Returns the derivation of the `.drv` file `drv_path`, whose `out` output is `out_path`.
    pub(crate) fn new(drv_path: StorePath, out_path: StorePath) -> Self {
        Derivation {
            drv_path,
            out_path,
            output: PhantomData,
        }
    }

    /// Returns the store path of the `out` output.
    #[must_use]
    pub fn out_path(&self) -> &StorePath {
        &self.out_path
    }

    /// Builds the `out` output, links it at `out_link` so the garbage collector keeps it, and
    /// returns it as a `T`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] and [`Error::Exit`] when nix fails, [`Error::Value`] when it prints something
    /// other than the store path, and whatever [`Output::from_out_path`] refuses.
    pub async fn build(&self, out_link: &Path) -> Result<T, T::Error> {
        let printed = run(
            nix()
                .args(["build", "--print-out-paths", "--out-link"])
                .arg(out_link)
                .arg(format!("{}^out", self.drv_path)),
            &[],
        )
        .await?;
        let out_path: StorePath = printed.text().trim_end().parse()?;
        T::from_out_path(out_path)
    }
}
