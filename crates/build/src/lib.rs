//! build: a revision becomes each host's system.
//!
//! nix reads three inputs. Two are trees in the store, each pinned by its NAR hash: belmont's at
//! the revision the lock pins, and infra's at the verified revision. [`tree`] exports a commit's
//! tree and adds it to the store, so no git runs in the build. The third is the host's
//! [`Document`], resolved by Rust.
//!
//! A [`Configuration`] is the three together. Evaluation is pure: one constant expression loads
//! belmont's flake from its tree and applies its `lib.compose` to the document and infra's tree.
//! [`Configuration::toplevel`] evaluates the system without building it, and its output path
//! identifies the host's system; `nix::build` realises it.
//!
//! # Examples
//!
//! The builder's pass over a verified revision, building each host whose system moved:
//!
//! ```no_run
//! use std::path::{Path, PathBuf};
//!
//! use build::{Configuration, Document};
//! use lock::{Declaration, ObjectId, Repository};
//! use nix::StorePath;
//!
//! # async fn pass(
//! #     infra: &Repository,
//! #     belmont: &Repository,
//! #     head: ObjectId,
//! #     deployed: impl Fn(&identity::Name) -> Option<StorePath>,
//! # ) -> build::Result<()> {
//! let infra = build::tree(infra, head).await?;
//! let declaration = Declaration::open(PathBuf::from(&infra.path).join("clusters/dev"))?;
//! let belmont = build::tree(belmont, declaration.belmont()).await?;
//! for (name, _) in declaration.hosts() {
//!     let document = Document::new(&declaration, name)?;
//!     let toplevel = Configuration::new(document, belmont.clone(), infra.clone())
//!         .toplevel()
//!         .await?;
//!     if deployed(name).as_ref() != Some(&toplevel.out) {
//!         let root = Path::new("/var/lib/belmont-builder").join(name.as_str());
//!         nix::build(&toplevel, &root).await?;
//!     }
//! }
//! # Ok(())
//! # }
//! ```

mod document;
mod error;

use lock::{ObjectId, Repository};
use nix::{Derivation, Expression, FlakeRef, Tree};

pub use document::Document;
pub use error::{Error, Result};

/// The expression every evaluation runs: belmont's flake, read from its tree, composes the document
/// over infra's tree, and `output` names one of the system's `system.build` outputs.
const COMPOSE: &str = "{ belmont, infra, document, output }:
  ((builtins.getFlake belmont).lib.compose (builtins.fromJSON document) (builtins.fetchTree infra))
  .config.system.build.${output}";

/// A host's NixOS configuration: its document, and the trees nix composes it from.
///
/// Every output of the system evaluates the same composition, so the store path of each is a
/// function of the document and the two trees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Configuration {
    document: Document,
    belmont: Tree,
    infra: Tree,
}

impl Configuration {
    /// Returns the configuration `belmont`'s `lib.compose` makes of `document` over `infra`.
    #[must_use]
    pub fn new(document: Document, belmont: Tree, infra: Tree) -> Self {
        Configuration {
            document,
            belmont,
            infra,
        }
    }

    /// Evaluates the system's toplevel, without building it.
    ///
    /// The derivation's output path identifies the host's system.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the document fails to write, and [`Error::Nix`] when the evaluation fails.
    pub async fn toplevel(&self) -> Result<Derivation> {
        self.evaluate("toplevel").await
    }

    /// Evaluates the output `output` of the system's `system.build`.
    async fn evaluate(&self, output: &str) -> Result<Derivation> {
        let document = tempfile::NamedTempFile::new()?;
        let json = serde_json::to_vec(&self.document).expect("a document renders as JSON");
        std::fs::write(document.path(), json)?;
        let expression = Expression::new(COMPOSE)
            .argstr("belmont", FlakeRef::from(&self.belmont))
            .argstr("infra", FlakeRef::from(&self.infra))
            .arg_from_file("document", document.path())
            .argstr("output", output);
        Ok(nix::evaluate(&expression).await?)
    }
}

/// Writes the tree of `commit` in `repository` into the store, pinned by its NAR hash: the store
/// path nix's own git fetch of the commit gives.
///
/// # Errors
///
/// [`Error::Lock`] when the tree fails to export, [`Error::Io`] when its directory fails to
/// create, and [`Error::Nix`] when nix fails to add it.
pub async fn tree(repository: &Repository, commit: ObjectId) -> Result<Tree> {
    let dir = tempfile::tempdir()?;
    repository.export(commit, dir.path())?;
    Ok(nix::add(dir.path()).await?)
}
