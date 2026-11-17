//! [`Derivation`]: an evaluated derivation, typed by its [`Output`], and the build that realises it.

use std::marker::PhantomData;
use std::path::Path;

use crate::daemon::Daemon;
use crate::error::{Error, Result};
use crate::store_path::StorePath;

/// The output of a derivation that belmont builds.
const OUT: &str = "out";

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
/// realises it into a `T`. [`Derivation::new`] names one an evaluation in another process wrote.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Derivation<T> {
    drv_path: StorePath,
    out_path: StorePath,
    output: PhantomData<fn() -> T>,
}

impl<T: Output> Derivation<T> {
    /// Returns the derivation of the `.drv` file `drv_path`, whose `out` output is `out_path`.
    #[must_use]
    pub fn new(drv_path: StorePath, out_path: StorePath) -> Self {
        Derivation {
            drv_path,
            out_path,
            output: PhantomData,
        }
    }

    /// Returns the store path of the `.drv` file.
    #[must_use]
    pub fn drv_path(&self) -> &StorePath {
        &self.drv_path
    }

    /// Returns the store path of the `out` output.
    #[must_use]
    pub fn out_path(&self) -> &StorePath {
        &self.out_path
    }

    /// Builds the `out` output through `daemon`, links it at `out_link` as a garbage collector
    /// root, and returns it as a `T`.
    ///
    /// The link replaces whatever `out_link` held, at once.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when the build fails, [`Error::Daemon`] and [`Error::Protocol`] when the
    /// daemon fails to answer, [`Error::OutLink`] when the link fails to write, and whatever
    /// [`Output::from_out_path`] refuses.
    pub async fn build(&self, daemon: &mut Daemon, out_link: &Path) -> Result<T, T::Error> {
        daemon.build_paths_with_results(&self.drv_path, OUT).await?;
        daemon.add_temp_root(&self.out_path).await?;
        let out_link = link(out_link, &self.out_path).map_err(|source| Error::OutLink {
            path: out_link.to_owned(),
            source,
        })?;
        daemon.add_indirect_root(&out_link).await?;
        T::from_out_path(self.out_path.clone())
    }
}

/// Points the link `out_link` at `store_path`, replacing it at once, and returns its absolute path.
fn link(out_link: &Path, store_path: &StorePath) -> std::io::Result<std::path::PathBuf> {
    let out_link = std::path::absolute(out_link)?;
    let directory = out_link.parent().unwrap_or(Path::new("/"));
    let target = std::path::PathBuf::from(store_path);
    tempfile::Builder::new()
        .make_in(directory, |path| std::os::unix::fs::symlink(&target, path))?
        .persist(&out_link)
        .map_err(|error| error.error)?;
    Ok(out_link)
}
