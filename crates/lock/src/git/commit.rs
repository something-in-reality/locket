//! Commit assembly, signing and verification. gix has no `git add`, so the tree is built from the
//! working tree with gix's own directory walk and its own worktree-to-object conversion; the commit
//! carries git's SSH signature (SSHSIG, namespace `git`) in a `gpgsig` header, placed where git
//! places it, over the commit as written without it.

use std::sync::atomic::AtomicBool;

use gix::ObjectId;
use gix::bstr::ByteSlice as _;
use gix::dir::entry::{Kind, Status};
use gix::dir::walk::EmissionMode;
use gix::objs::WriteTo as _;
use gix::objs::commit::SIGNATURE_FIELD_NAME;
use identity::{Id, Root, Seed, SshSig};
use ssh_key::LineEnding;

use crate::error::{Error, Result};

/// The namespace git signs commits under.
pub(crate) const NAMESPACE: &str = "git";

/// The interrupt a directory walk polls, which nothing raises.
static UNINTERRUPTED: AtomicBool = AtomicBool::new(false);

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
    let found = repo.find_commit(commit)?;
    let (armor, signed) = found.signature()?.ok_or(Error::Unsigned { commit })?;
    let signature: SshSig = armor
        .to_str()
        .map_err(|source| Error::Signature {
            commit,
            source: Box::new(source),
        })?
        .parse()
        .map_err(|source: ssh_key::Error| Error::Signature {
            commit,
            source: Box::new(source),
        })?;
    root.verify(NAMESPACE, &signed.to_bstring(), &signature)
        .map_err(|source| Error::Signature {
            commit,
            source: Box::new(source),
        })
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
