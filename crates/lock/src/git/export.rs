//! Export: a commit's tree written to a directory as its objects hold it, with no filter applied,
//! which is the tree nix's own git fetch reads.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use gix::ObjectId;
use gix::bstr::ByteSlice as _;
use gix::object::tree::EntryKind;
use gix::traverse::tree::Recorder;

use crate::error::{Error, Result};

/// Writes the tree of `commit` into `dir`: each blob a file, executable where git marks it, each
/// link a symbolic link, and each tree a directory.
pub(crate) fn export(repo: &gix::Repository, commit: ObjectId, dir: &Path) -> Result<()> {
    let mut recorder = Recorder::default();
    repo.find_commit(commit)?
        .tree()?
        .traverse()
        .breadthfirst(&mut recorder)?;
    fs_err::create_dir_all(dir)?;
    for entry in recorder.records {
        let path = dir.join(gix::path::from_bstr(entry.filepath.as_bstr()));
        match entry.mode.kind() {
            EntryKind::Tree => fs_err::create_dir_all(&path)?,
            EntryKind::Blob | EntryKind::BlobExecutable => {
                fs_err::write(&path, &repo.find_blob(entry.oid)?.data)?;
                if entry.mode.is_executable() {
                    fs_err::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
                }
            }
            EntryKind::Link => {
                let target = repo.find_blob(entry.oid)?;
                fs_err::os::unix::fs::symlink(gix::path::from_bstr(target.data.as_bstr()), &path)?;
            }
            EntryKind::Commit => {
                return Err(Error::declared(format!(
                    "expected a tree of files, found the submodule `{}` in commit {commit}",
                    entry.filepath
                )));
            }
        }
    }
    Ok(())
}
