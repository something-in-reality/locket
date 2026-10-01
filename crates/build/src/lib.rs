//! build: a revision becomes each host's system, and a system becomes a disk.
//!
//! nix reads three inputs. Two are trees in the store, each pinned by its NAR hash: belmont's at
//! the revision the lock pins, and infra's at the verified revision. [`tree`] exports a commit's
//! tree and adds it to the store, so no git runs in the build. The third is the host's
//! [`Document`], resolved by Rust.
//!
//! A [`Configuration`] is the three together. Evaluation is pure: one constant expression loads
//! belmont's flake from its tree and applies its `lib.compose` to the document and infra's tree.
//! [`Configuration::toplevel`] evaluates the system without building it, and its output path
//! identifies the host's system; [`nix::Derivation::build`] realises it.
//!
//! [`Configuration::image`] evaluates the same system's disk: a raw GPT image holding an ESP,
//! which boots the system through systemd-boot, and the pool, which holds the system's closure.
//! One composition gives the generic image of an architecture, from [`Document::generic`], and a
//! host's own image, from [`Document::new`]. An [`Image`] is a host's disk: [`Image::stamp`]
//! copies the built disk with the host's credential, and [`Image::pack`] writes it as GCE imports
//! one.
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
//!     let configuration = Configuration {
//!         document: &document,
//!         belmont: &belmont,
//!         infra: &infra,
//!     };
//!     let toplevel = configuration.toplevel().await?;
//!     if deployed(name).as_ref() != Some(&toplevel.out) {
//!         let out_link = Path::new("/var/lib/belmont-builder").join(name.as_str());
//!         toplevel.build(&out_link).await?;
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! `belmont build --with-closure`: a first host's own image, stamped with its credential.
//!
//! ```no_run
//! use std::path::Path;
//!
//! use build::{Configuration, Document, Image};
//! use identity::{Name, Root, Seed};
//! use lock::Declaration;
//! use nix::Tree;
//!
//! # async fn first(
//! #     declaration: &Declaration,
//! #     root: &Seed<Root>,
//! #     host: &Name,
//! #     belmont: &Tree,
//! #     infra: &Tree,
//! # ) -> build::Result<()> {
//! let document = Document::new(declaration, host)?;
//! let configuration = Configuration {
//!     document: &document,
//!     belmont,
//!     infra,
//! };
//! let built = configuration.image().await?.build(Path::new("result")).await?;
//! let credential = declaration.credential(root, host)?;
//! Image::stamp(&built, &credential, format!("{host}.raw"))?;
//! # Ok(())
//! # }
//! ```

mod document;
mod error;
mod image;

use lock::{ObjectId, Repository};
use nix::{Derivation, Expression, FlakeRef, Tree};

pub use document::Document;
pub use error::{Error, Result};
pub use image::Image;

/// The expression every evaluation runs: belmont's flake, read from its tree, composes the document
/// over infra's tree into a NixOS system.
const COMPOSE: &str = "{ belmont, infra, document }:
  (builtins.getFlake belmont).lib.compose (builtins.fromJSON document) (builtins.fetchTree infra)";

/// A host's NixOS configuration: its document, and the trees nix composes it from.
///
/// Every output of the system evaluates the same composition, so the store path of each is a
/// function of the document and the two trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Configuration<'a> {
    /// The host's document.
    pub document: &'a Document,
    /// belmont's tree, whose `lib.compose` composes the system.
    pub belmont: &'a Tree,
    /// infra's tree, which the document's paths name files of.
    pub infra: &'a Tree,
}

impl Configuration<'_> {
    /// Evaluates the system's toplevel, without building it.
    ///
    /// The derivation's output path identifies the host's system.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the document fails to write, and [`Error::Nix`] when the evaluation fails.
    pub async fn toplevel(&self) -> Result<Derivation> {
        self.evaluate("config.system.build.toplevel").await
    }

    /// Evaluates the system's disk image, without building it.
    ///
    /// The derivation's output holds the disk [`Image::stamp`] copies.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the document fails to write, and [`Error::Nix`] when the evaluation fails.
    pub async fn image(&self) -> Result<Derivation> {
        self.evaluate("config.system.build.image").await
    }

    /// Evaluates the attribute `attribute` of the composed system.
    async fn evaluate(&self, attribute: &str) -> Result<Derivation> {
        let document = tempfile::NamedTempFile::new()?;
        let json = serde_json::to_vec(self.document).expect("a document renders as JSON");
        std::fs::write(document.path(), json)?;
        let expression = Expression::new(COMPOSE)
            .argstr("belmont", FlakeRef::from(self.belmont))
            .argstr("infra", FlakeRef::from(self.infra))
            .arg_from_file("document", document.path());
        Ok(expression.evaluate(attribute).await?)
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
    Ok(Tree::add(dir.path()).await?)
}
