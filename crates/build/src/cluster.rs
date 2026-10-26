//! [`Cluster`]: the cluster one verified commit declares, with belmont at the commit its lock
//! pins, both trees in the store, ready to evaluate each host's system and image.

use identity::{Name, ReadKey};
use lock::{CLUSTERS, Commit, Declaration, Host, Repository, Revision};
use nix::{Derivation, Expression, FlakeRef, Output, Platform, System, Tree};
use tokio::task::block_in_place;

use crate::error::Result;
use crate::image::Image;
use crate::input::Input;

/// The expression every evaluation runs: belmont's flake, read from its tree, composes the host
/// input over infra's tree into a NixOS system.
const COMPOSE: &str = "{ belmont, infra, host }:
  (builtins.getFlake belmont).lib.compose (builtins.fromTOML host) (builtins.fetchTree infra)";

/// The attribute of a composed system its toplevel is.
const TOPLEVEL: &str = "config.system.build.toplevel";

/// The attribute of a composed system its disk image is.
const IMAGE: &str = "config.system.build.image";

/// A cluster as one verified commit declares it: its [`Declaration`], infra's tree at the commit,
/// and belmont's tree at the commit the lock pins, both in the store and pinned by their NAR
/// hashes.
///
/// Every output evaluates one constant expression: belmont's `lib.compose` over a host's input and
/// infra's tree. Evaluation is pure and refuses import-from-derivation, so each output's store
/// path is a function of the host input and the two trees, and a commit outside a host's
/// selections leaves the host's store paths as they were.
///
/// # Examples
///
/// The builder's pass over a verified head, building each host whose system moved:
///
/// ```no_run
/// use std::path::Path;
///
/// use build::Cluster;
/// use identity::{Name, ReadKey};
/// use lock::{Commit, Repository};
/// use nix::System;
///
/// # async fn pass(
/// #     commit: Commit<'_>,
/// #     name: &Name,
/// #     belmont: &Repository,
/// #     key: &ReadKey,
/// #     deployed: impl Fn(&Name) -> Option<System>,
/// # ) -> build::Result<()> {
/// let cluster = Cluster::new(commit, name, belmont, key).await?;
/// for host in cluster.declaration().hosts() {
///     let system = cluster.system(host).await?;
///     if deployed(host.name()).as_ref().map(System::store_path) != Some(system.out_path()) {
///         let out_link = Path::new("/var/lib/belmont-builder").join(host.name().as_str());
///         system.build(&out_link).await?;
///     }
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cluster {
    declaration: Declaration,
    belmont: Tree,
    infra: Tree,
}

impl Cluster {
    /// Exports infra's tree at `commit`, opens the declaration of the cluster `name` from it,
    /// fetches belmont at the commit its lock pins into `belmont` with `key`, and exports
    /// belmont's tree; both trees are added to the store.
    ///
    /// Exporting a tree and opening the declaration block, so they run under
    /// [`tokio::task::block_in_place`] on the commit they borrow.
    ///
    /// # Errors
    ///
    /// [`Error::Lock`](crate::Error::Lock) when a tree fails to export, the declaration fails to
    /// open, or the fetch fails, [`Error::Io`](crate::Error::Io) when a directory fails to create,
    /// and [`Error::Nix`](crate::Error::Nix) when nix fails to add a tree.
    ///
    /// # Panics
    ///
    /// Panics on tokio's current-thread runtime: `block_in_place` hands the thread's other tasks
    /// to the multi-thread runtime's other workers.
    pub async fn new(
        commit: Commit<'_>,
        name: &Name,
        belmont: &Repository,
        key: &ReadKey,
    ) -> Result<Cluster> {
        let infra = tempfile::tempdir()?;
        let declaration = block_in_place(|| -> Result<Declaration> {
            commit.export(infra.path())?;
            Ok(Declaration::open(
                infra.path().join(CLUSTERS).join(name.as_str()),
            )?)
        })?;
        let pin = Revision::Commit(declaration.belmont());
        belmont
            .fetch(&declaration.repositories().belmont, key, &pin)
            .await?;
        let pinned = tempfile::tempdir()?;
        block_in_place(|| -> Result<()> {
            Ok(commit.belmont(name, belmont)?.export(pinned.path())?)
        })?;
        Ok(Cluster {
            belmont: Tree::add(pinned.path()).await?,
            infra: Tree::add(infra.path()).await?,
            declaration,
        })
    }

    /// Returns the cluster's declaration.
    #[must_use]
    pub fn declaration(&self) -> &Declaration {
        &self.declaration
    }

    /// Evaluates `host`'s system, whose toplevel's store path identifies it before it is built.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn system(&self, host: &Host) -> Result<Derivation<System>> {
        self.evaluate(&Input::host(&self.declaration, host), TOPLEVEL)
            .await
    }

    /// Evaluates `host`'s own image: its system's disk, which boots straight into it.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn image(&self, host: &Host) -> Result<Derivation<Image>> {
        self.evaluate(&Input::host(&self.declaration, host), IMAGE)
            .await
    }

    /// Evaluates the generic image of `platform`: the disk of the system that composes no host,
    /// which a host boots with its credential before it converges.
    ///
    /// # Errors
    ///
    /// [`Error::Nix`](crate::Error::Nix) when the evaluation fails.
    pub async fn generic_image(&self, platform: Platform) -> Result<Derivation<Image>> {
        self.evaluate(&Input::generic(&self.declaration, platform), IMAGE)
            .await
    }

    /// Evaluates `attribute` of the system `input` composes.
    async fn evaluate<T: Output>(
        &self,
        input: &Input<'_>,
        attribute: &str,
    ) -> Result<Derivation<T>> {
        let expression = Expression::new(COMPOSE)
            .argstr("belmont", FlakeRef::from(&self.belmont))
            .argstr("infra", FlakeRef::from(&self.infra))
            .arg_from_stdin("host", input.to_toml());
        Ok(expression.evaluate(attribute).await?)
    }
}
