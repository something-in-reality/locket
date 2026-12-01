//! [`Derivation`]: an evaluated derivation, typed by its [`Output`], and the build that realises it.

use std::marker::PhantomData;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::daemon::Daemon;
use crate::error::{Error, Result};
use crate::store_path::StorePath;

/// The output of a derivation that belmont builds.
const OUT: &str = "out";

/// What building a derivation produces, constructed from the derivation nix built.
///
/// [`Derivation::build`] builds the output, then constructs the value from its derivation. A type
/// reads what the build left at the derivation's out path, such as a description of the files it
/// holds, and refuses a path that lacks it. A derivation comes from evaluation or from a record,
/// so an output names the store path of a derivation and no other.
pub trait Output: Sized {
    /// What constructing the output refuses, which holds nix's own refusals.
    type Error: From<Error>;

    /// Returns the output nix built from `derivation`, at its out path.
    ///
    /// # Errors
    ///
    /// The type's own refusal of what it finds at the out path.
    fn from_derivation(derivation: &Derivation<Self>) -> Result<Self, Self::Error>;
}

/// A derivation, evaluated and written into the store: its `.drv` file, and the store path its
/// `out` output builds, which identifies the output before it is built.
///
/// [`Expression::evaluate`](crate::Expression::evaluate) returns one, and [`Derivation::build`]
/// realises it into a `T` in any store that holds the `.drv` file's closure. serde writes the two
/// store paths, so a record carries a derivation from the store that evaluated it to the stores
/// that build it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(bound = "")]
pub struct Derivation<T> {
    drv_path: StorePath,
    out_path: StorePath,
    #[serde(skip)]
    output: PhantomData<fn() -> T>,
}

impl<T: Output> Derivation<T> {
    /// Returns the derivation of the `.drv` file `drv_path`, whose `out` output is `out_path`.
    #[must_use]
    pub(crate) fn new(drv_path: StorePath, out_path: StorePath) -> Self {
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

    /// Returns whether the store `daemon` serves holds the `out` output as a valid path. The
    /// output is a temporary root of `daemon`'s connection from then on, so a store that holds it
    /// keeps it while the connection lasts.
    ///
    /// # Errors
    ///
    /// [`Error::Daemon`], [`Error::Protocol`] and [`Error::Refused`] when the daemon fails to
    /// answer.
    pub async fn built(&self, daemon: &mut Daemon) -> Result<bool> {
        daemon.add_temp_root(&self.out_path).await?;
        Ok(daemon.query_path_info(&self.out_path).await?.is_some())
    }

    /// Realises the `out` output through `daemon`, links it at `out_link` as a garbage collector
    /// root, and returns it as a `T`.
    ///
    /// A store whose output is [`built`](Derivation::built) links it as it is, and any other
    /// builds it from the `.drv` file's closure, which the store holds. The link replaces whatever
    /// `out_link` held, at once.
    ///
    /// # Errors
    ///
    /// [`Error::Build`] when nix reports the build failed, [`Error::Daemon`], [`Error::Protocol`]
    /// and [`Error::Refused`] when the daemon fails to answer, [`Error::OutLink`] when the link fails to write, and whatever
    /// [`Output::from_derivation`] refuses.
    pub async fn build(&self, daemon: &mut Daemon, out_link: &Path) -> Result<T, T::Error> {
        if !self.built(daemon).await? {
            daemon.build_paths_with_results(&self.drv_path, OUT).await?;
        }
        let out_link = link(out_link, &self.out_path).map_err(|source| Error::OutLink {
            path: out_link.to_owned(),
            source,
        })?;
        daemon.add_indirect_root(&out_link).await?;
        T::from_derivation(self)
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
