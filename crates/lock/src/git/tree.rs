//! A commit's tree as nix's store models it: each blob a regular file, executable where git marks
//! it, each link a symbolic link to the target its blob holds, and each tree a directory.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;
use std::path::PathBuf;

use gix::ObjectId;
use gix::bstr::{BStr, BString, ByteSlice as _, ByteVec as _};
use gix::object::tree::EntryKind;
use nix::FileSystemObject;

use crate::error::{Error, Result};

/// Returns the tree of `commit` as a file system object.
pub(crate) fn tree(repo: &gix::Repository, commit: ObjectId) -> Result<FileSystemObject> {
    directory(&repo.find_commit(commit)?.tree()?, commit, BStr::new(""))
}

/// Returns `tree`, at `path` in the tree of `commit`, as a directory.
fn directory(tree: &gix::Tree<'_>, commit: ObjectId, path: &BStr) -> Result<FileSystemObject> {
    let repo = tree.repo;
    let mut entries = BTreeMap::new();
    for entry in tree.iter() {
        let entry = entry?;
        let mut entry_path = BString::from(path);
        if !entry_path.is_empty() {
            entry_path.push_byte(b'/');
        }
        entry_path.push_str(entry.filename());
        let object = match entry.kind() {
            EntryKind::Tree => {
                directory(&repo.find_tree(entry.id())?, commit, entry_path.as_bstr())?
            }
            EntryKind::Blob | EntryKind::BlobExecutable => FileSystemObject::Regular {
                executable: entry.mode().is_executable(),
                contents: repo.find_blob(entry.id())?.take_data(),
            },
            EntryKind::Link => FileSystemObject::Symlink {
                target: PathBuf::from(OsString::from_vec(repo.find_blob(entry.id())?.take_data())),
            },
            EntryKind::Commit => {
                return Err(Error::declared(format!(
                    "expected a tree of files, found the submodule `{entry_path}` in commit {commit}"
                )));
            }
        };
        entries.insert(OsString::from_vec(entry.filename().to_vec()), object);
    }
    Ok(FileSystemObject::Directory(entries))
}
