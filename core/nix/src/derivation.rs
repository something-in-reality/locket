//! [`Derivation`], an evaluated derivation typed by its [`Output`].

use std::marker::PhantomData;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::daemon::Daemon;
use crate::error::{Error, Result};
use crate::log::Building;
#[cfg(doc)]
use crate::log::Builds;
use crate::store_path::StorePath;

/// The output of a derivation that locket evaluates and builds.
pub(crate) const OUT: &str = "out";

/// What building a derivation produces.
///
/// An implementation may read what the build left at the out path and refuse a path that lacks
/// it.
pub trait Output: Sized {
    /// The error of constructing the output, which includes nix's [`Error`].
    type Error: From<Error>;

    /// Returns the output nix built from `derivation`, at its out path.
    ///
    /// # Errors
    ///
    /// The type's error if the out path is not such an output.
    fn from_derivation(derivation: &Derivation<Self>) -> Result<Self, Self::Error>;
}

/// A derivation in the store: its `.drv` file and the store path of its `out` output, known
/// before it is built.
///
/// Created by [`Expression::evaluate`](crate::Expression::evaluate). serde writes the two store
/// paths, so a record carries a derivation from the store that evaluated it to those that build
/// it.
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

    /// Returns the same derivation with its output read as a `U`, as [`NonNull::cast`] reads
    /// the same pointer as another type.
    ///
    /// [`NonNull::cast`]: std::ptr::NonNull::cast
    #[must_use]
    pub fn cast<U: Output>(self) -> Derivation<U> {
        Derivation::new(self.drv_path, self.out_path)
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

    /// Returns whether `daemon`'s store holds the `out` output as a valid path.
    ///
    /// The output becomes a temporary root of `daemon`'s connection, so a store that holds it
    /// keeps it while the connection lasts.
    ///
    /// # Errors
    ///
    /// The errors of every [`Daemon`] operation.
    pub async fn built(&self, daemon: &mut Daemon) -> Result<bool> {
        daemon.add_temp_root(&self.out_path).await?;
        Ok(daemon.query_path_info(&self.out_path).await?.is_some())
    }

    /// Realises the `out` output in `daemon`'s store, roots it at `out_link`, and returns it as a
    /// `T`, calling `building` with each progress of the realisation's [`Builds`] and each build
    /// log line ([`Building`]).
    ///
    /// The store must hold the `.drv` file's closure; an output already
    /// [`built`](Derivation::built) is not rebuilt. The link atomically replaces what `out_link`
    /// held.
    ///
    /// # Errors
    ///
    /// The errors of every [`Daemon`] operation, [`Error::Build`] if the build fails,
    /// [`Error::Io`] if the link cannot be written, and the errors of
    /// [`Output::from_derivation`].
    pub async fn build(
        &self,
        daemon: &mut Daemon,
        out_link: &Path,
        building: impl FnMut(Building),
    ) -> Result<T, T::Error> {
        if !self.built(daemon).await? {
            daemon
                .build_paths_with_results(&self.drv_path, OUT, building)
                .await?;
        }
        let out_link = link(out_link, &self.out_path).map_err(|source| Error::Io {
            action: "write link",
            subject: out_link.display().to_string(),
            source,
        })?;
        daemon.add_indirect_root(&out_link).await?;
        T::from_derivation(self)
    }
}

impl Output for StorePath {
    type Error = Error;

    /// Returns the `out` output's store path: any output, as a build of the project's checks
    /// gives one.
    fn from_derivation(derivation: &Derivation<Self>) -> Result<Self> {
        Ok(derivation.out_path.clone())
    }
}

/// Atomically points the link `out_link` at `store_path` and returns its absolute path.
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
