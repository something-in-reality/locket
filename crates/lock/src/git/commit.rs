//! [`Commit`]: a commit the builder may build from, and the commit's assembly, signing and
//! verification. The tree is built from the working tree as `git add -A` stages it, with gix's
//! directory walk and its worktree-to-object conversion; the commit carries git's SSH signature
//! (SSHSIG, namespace `git`) in a `gpgsig` header, placed where git places it, over the commit as
//! written without it.

use std::path::Path;

use gix::ObjectId;
use gix::bstr::ByteSlice as _;
use gix::dir::entry::{Kind, Status};
use gix::dir::walk::EmissionMode;
use gix::objs::WriteTo as _;
use gix::objs::commit::SIGNATURE_FIELD_NAME;
use identity::{Id, Name, Root, Seed, SshSig};
use nix::FileSystemObject;
use ssh_key::LineEnding;

use crate::error::{Error, Result};
use crate::git::{Repository, UNINTERRUPTED, joined, tree};
use crate::manifest::CLUSTERS;
use crate::resolution::{LOCK, Lock};

/// The namespace git signs commits under.
pub(crate) const NAMESPACE: &str = "git";

/// A commit the builder may build from, borrowing the repository that holds it, as
/// `gix::Commit<'repo>` does.
///
/// Two paths make one. [`Repository::verify`] accepts infra's head when the root signed it and it
/// descends from the commit last deployed; [`Commit::belmont`] follows such a commit's lock to the
/// belmont commit it pins. A commit's tree reaches nix only through [`Commit::tree`].
///
/// # Examples
///
/// The builder's pass over a fetched head: infra's tree, its declaration, and belmont at the pin.
///
/// ```no_run
/// use identity::{Id, ReadKey, Root};
/// use lock::{Declaration, ObjectId, Repository, Revision};
/// use nix::{Daemon, Tree};
///
/// # async fn pass(
/// #     infra: &Repository,
/// #     belmont: &Repository,
/// #     key: &ReadKey,
/// #     root: Id<Root>,
/// #     head: ObjectId,
/// #     deployed: Option<ObjectId>,
/// #     daemon: &mut Daemon,
/// # ) -> Result<(), Box<dyn std::error::Error>> {
/// let commit = infra.verify(head, root, deployed)?;
/// let tree = Tree::add(daemon, &commit.tree().await?).await?;
/// let declaration = Declaration::open(std::path::PathBuf::from(tree.store_path()).join("clusters/dev"))?;
/// let pin = Revision::Commit(declaration.belmont());
/// belmont.fetch(&declaration.repositories().belmont, key, &pin).await?;
/// let pinned = commit.belmont(declaration.name(), belmont)?;
/// Tree::add(daemon, &pinned.tree().await?).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Commit<'repo> {
    repository: &'repo Repository,
    id: ObjectId,
}

impl<'repo> Commit<'repo> {
    /// Returns the commit `id` of `repository`.
    pub(crate) fn new(repository: &'repo Repository, id: ObjectId) -> Self {
        Commit { repository, id }
    }

    /// Returns the commit's id.
    #[must_use]
    pub fn id(&self) -> ObjectId {
        self.id
    }

    /// Returns the commit's tree as a file system object, byte for byte as its blobs hold it: the
    /// tree nix's own git fetch of the commit reads. The tree is read on tokio's blocking pool,
    /// through a clone of the repository's handle.
    ///
    /// # Errors
    ///
    /// [`Error::Git`] when the commit or an object of its tree is absent, and [`Error::Declared`]
    /// when its tree holds a submodule.
    pub async fn tree(&self) -> Result<FileSystemObject> {
        let (repository, id) = (self.repository.clone(), self.id);
        joined(
            tokio::task::spawn_blocking(move || tree::tree(&repository.to_thread_local(), id))
                .await,
        )
    }

    /// Returns the belmont commit that the lock of the cluster `cluster` pins at this commit, from
    /// `belmont`, which holds it once fetched.
    ///
    /// The pin is read from this commit's own tree, so the belmont commit is the one the verified
    /// commit names.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`] when the commit's tree holds no `clusters/<cluster>/cluster.lock`,
    /// whatever [`Lock::from_str`](std::str::FromStr::from_str) refuses of it, and [`Error::Git`]
    /// when `belmont` lacks the pinned commit.
    pub fn belmont<'b>(&self, cluster: &Name, belmont: &'b Repository) -> Result<Commit<'b>> {
        let path = Path::new(CLUSTERS).join(cluster.as_str()).join(LOCK);
        let repo = self.repository.to_thread_local();
        let entry = repo
            .find_commit(self.id)?
            .tree()?
            .lookup_entry_by_path(&path)?
            .ok_or_else(|| {
                Error::declared(format!(
                    "expected {} in commit {}, found none",
                    path.display(),
                    self.id
                ))
            })?;
        let text = String::from_utf8(entry.object()?.detach().data).map_err(|_| {
            Error::declared(format!(
                "expected {} in commit {} to be UTF-8, found other bytes",
                path.display(),
                self.id
            ))
        })?;
        let pin = text.parse::<Lock>()?.belmont();
        belmont.to_thread_local().find_commit(pin)?;
        Ok(Commit::new(belmont, pin))
    }
}

/// Returns the tree the working tree's files make, as `git add -A` stages them: every tracked and
/// untracked file, ignored ones left out, each converted through the repository's filters, with
/// its mode from the filesystem.
pub(crate) fn snapshot(repo: &gix::Repository) -> Result<ObjectId> {
    let (mut pipeline, index) = repo.filter_pipeline(None)?;
    let options = repo
        .dirwalk_options()?
        .emit_tracked(true)
        .emit_untracked(EmissionMode::Matching)
        .emit_ignored(None)
        .recurse_repositories(false);
    let mut editor = repo.edit_tree(ObjectId::empty_tree(repo.object_hash()))?;
    let walk = repo.dirwalk_iter(
        index.clone(),
        None::<&str>,
        (&UNINTERRUPTED).into(),
        options,
    )?;
    for item in walk {
        let entry = item?.entry;
        if !matches!(entry.status, Status::Tracked | Status::Untracked) {
            continue;
        }
        match entry.disk_kind {
            Some(Kind::File | Kind::Symlink) => {}
            Some(Kind::Repository) => {
                return Err(Error::declared(format!(
                    "expected files in the working tree, found the repository `{}`",
                    entry.rela_path
                )));
            }
            Some(Kind::Directory | Kind::Untrackable) | None => continue,
        }
        if let Some((id, kind, _)) =
            pipeline.worktree_file_to_object(entry.rela_path.as_bstr(), &index)?
        {
            editor.upsert(entry.rela_path.as_bstr(), kind, id)?;
        }
    }
    Ok(editor.write()?.detach())
}

/// Signs `commit` under the root: the SSHSIG of the commit as written, in a `gpgsig` header after
/// every other header.
pub(crate) fn sign(root: &Seed<Root>, mut commit: gix::objs::Commit) -> gix::objs::Commit {
    let mut payload = Vec::new();
    commit
        .write_to(&mut payload)
        .expect("a commit writes into a buffer");
    let signature = root
        .sign(NAMESPACE, &payload)
        .to_pem(LineEnding::LF)
        .expect("an SSH signature encodes as PEM");
    commit
        .extra_headers
        .push((SIGNATURE_FIELD_NAME.into(), signature.into()));
    commit
}

/// Checks `commit` carries the root's SSH signature over its own bytes.
pub(crate) fn signed_by(repo: &gix::Repository, commit: ObjectId, root: Id<Root>) -> Result<()> {
    let refused =
        |source: Box<dyn std::error::Error + Send + Sync>| Error::Signature { commit, source };
    let found = repo.find_commit(commit)?;
    let (armor, signed) = found.signature()?.ok_or(Error::Unsigned { commit })?;
    let signature: SshSig = armor
        .to_str()
        .map_err(|source| refused(Box::new(source)))?
        .parse()
        .map_err(|source: ssh_key::Error| refused(Box::new(source)))?;
    root.verify(NAMESPACE, &signed.to_bstring(), &signature)
        .map_err(|source| refused(Box::new(source)))
}

/// Returns whether `head` is `base` or descends from it.
pub(crate) fn descends(repo: &gix::Repository, head: ObjectId, base: ObjectId) -> Result<bool> {
    if head == base {
        return Ok(true);
    }
    for info in repo.rev_walk([head]).all()? {
        if info?.id == base {
            return Ok(true);
        }
    }
    Ok(false)
}
