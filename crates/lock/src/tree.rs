//! The infra directory, read as nix's store models it, and the walk over it: one path a host
//! imports under one root becomes the modules nix imports and the files it manages. The walk runs
//! once, in Rust, and nix reads its result as given.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::ops::Index;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use nix::FileSystemObject;
use serde::Deserialize;
use strum::{Display, EnumString, IntoStaticStr};

use crate::error::{Error, Result};
use crate::host::Import;
use crate::secret;

/// One of the infra directory's three roots. An import names a directory at the top level of one
/// of them. `programs/` and `settings/` are read alike, and `users/` names a user. Each is spelled
/// as its directory.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display, EnumString, IntoStaticStr,
)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum Root {
    /// `programs/`: what a host runs.
    Programs,
    /// `settings/`: how a host is configured.
    Settings,
    /// `users/`: who a host carries.
    Users,
}

/// A top-level name in one of the three roots: lowercase letters, digits and dashes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct RootName(String);

impl RootName {
    /// Returns the name as the import spells it.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RootName {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        let plain = !text.is_empty()
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if plain {
            Ok(RootName(text))
        } else {
            Err(Error::value(
                "a top-level import name of lowercase letters, digits and dashes",
                text,
            ))
        }
    }
}

/// The tree of managed files, at any depth of an import: `home/`, which lands below each carrying
/// user's home.
pub(crate) const HOME: &str = "home";

/// Returns whether a path component names the `home/` tree.
fn is_home(component: &OsStr) -> bool {
    component == HOME
}

/// Every directory a cluster's hosts import, walked once, by root and name.
#[derive(Debug, Default)]
pub(crate) struct Imports(BTreeMap<Root, BTreeMap<String, Contents>>);

impl Imports {
    /// Walks each of `imports` within `infra`, the infra directory, that is yet to be walked, and
    /// keeps it.
    pub(crate) fn walk<'a>(
        &mut self,
        infra: &FileSystemObject,
        imports: impl IntoIterator<Item = Import<'a>>,
    ) -> Result<()> {
        for Import { root, name, .. } in imports {
            let walked = self.0.entry(root).or_default();
            if !walked.contains_key(name) {
                walked.insert(name.to_owned(), contents(infra, root, name)?);
            }
        }
        Ok(())
    }
}

impl Index<(Root, &str)> for Imports {
    type Output = Contents;

    /// Returns the contents of the import `name` under `root`.
    ///
    /// # Panics
    ///
    /// Panics when the walk covered no such import.
    fn index(&self, (root, name): (Root, &str)) -> &Contents {
        &self.0[&root][name]
    }
}

/// What one import holds, walked: the modules nix imports, and the files it manages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Contents {
    /// The `.nix` fragments, infra-relative. A leaf is its directory.
    pub(crate) modules: Vec<String>,
    /// The files it manages, in walk order.
    pub(crate) files: Vec<ManagedFile>,
}

/// One managed file: its source in the infra directory, and its path below the home of each
/// user that carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManagedFile {
    /// The file's infra-relative path.
    pub(crate) source: String,
    /// Its path below a home, a sealed file's suffix off.
    pub(crate) destination: String,
    /// Whether the source is sealed, a `.secret`.
    pub(crate) sealed: bool,
}

impl ManagedFile {
    /// Returns the destination as the tree states it, `~/<path>`, the associated data a secret is
    /// rekeyed with.
    pub(crate) fn home(&self) -> String {
        format!("~/{}", self.destination)
    }
}

/// Walks the directory `root/name` within `infra`: its modules and its managed files.
fn contents(infra: &FileSystemObject, root: Root, name: &str) -> Result<Contents> {
    let top: &'static str = root.into();
    let dir = Path::new(top).join(name);
    let Some(object @ FileSystemObject::Directory(_)) = within(infra, &dir) else {
        return Err(Error::declared(format!(
            "expected a directory `{name}` at the top level of {root}/, found none"
        )));
    };
    let mut files = Vec::new();
    walk(object, &dir, &mut files)?;
    Ok(Contents {
        modules: modules(&dir, &files),
        files: managed_files(&dir, &files),
    })
}

/// Returns the object at `path` within `directory`.
pub(crate) fn within<'a>(
    directory: &'a FileSystemObject,
    path: &Path,
) -> Option<&'a FileSystemObject> {
    path.iter()
        .try_fold(directory, |object, name| match object {
            FileSystemObject::Directory(entries) => entries.get(name),
            FileSystemObject::Regular { .. } | FileSystemObject::Symlink { .. } => None,
        })
}

/// One file of an import, as the walk read it: where it sits.
#[derive(Debug)]
struct File {
    path: PathBuf,
}

/// The extension `import` resolves a fragment by.
const NIX: &str = ".nix";

/// The fragment `import <dir>` resolves a directory through.
const DEFAULT: &str = "default.nix";

/// Returns the modules of `dir` and everything below it nix reads, in walk order.
///
/// A directory whose only `.nix` is `default.nix` is a leaf, imported as itself, and its
/// subdirectories are its own implementation; any other is a group, importing every fragment and
/// walking every subdirectory. `home/` holds managed files wherever it sits.
fn modules(dir: &Path, files: &[File]) -> Vec<String> {
    let (fragments, subdirs) = children(dir, files);
    if !fragments.is_empty() && fragments.iter().all(|file| named(&file.path) == DEFAULT) {
        return vec![relative(dir)];
    }
    let mut found: Vec<String> = fragments.iter().map(|file| relative(&file.path)).collect();
    for (subdir, below) in subdirs {
        found.extend(modules(&subdir, below));
    }
    found
}

/// Returns the `.nix` fragments `dir` holds and the subdirectories below it, each with the files it
/// holds, in the walk's sorted order. `home/` trees are skipped; [`managed_files`] reads them.
fn children<'a>(dir: &Path, files: &'a [File]) -> (Vec<&'a File>, Vec<(PathBuf, &'a [File])>) {
    let (mut fragments, mut subdirs) = (Vec::new(), Vec::new());
    for below in files.chunk_by(|a, b| child_of(dir, a) == child_of(dir, b)) {
        let name = child_of(dir, &below[0]);
        if is_home(name) {
            continue;
        }
        if below[0].path.parent() == Some(dir) {
            if named(&below[0].path).ends_with(NIX) {
                fragments.push(&below[0]);
            }
        } else {
            subdirs.push((dir.join(name), below));
        }
    }
    (fragments, subdirs)
}

/// Returns the component of `file` directly below `dir`.
fn child_of<'a>(dir: &Path, file: &'a File) -> &'a OsStr {
    file.path
        .strip_prefix(dir)
        .expect("the walk yields paths below the import")
        .iter()
        .next()
        .expect("a path below the import has a first component")
}

/// Returns a path's final component.
fn named(path: &Path) -> Cow<'_, str> {
    path.file_name().unwrap_or_default().to_string_lossy()
}

/// Returns every file the import manages, in walk order: a `home/` tree's, a sealed file's
/// suffix off its destination.
fn managed_files(dir: &Path, files: &[File]) -> Vec<ManagedFile> {
    files
        .iter()
        .filter_map(|file| home_of(dir, &file.path).map(|below| (&file.path, below)))
        .map(|(path, below)| {
            let sealed = secret::sealed_stem(&named(path)).is_some();
            let destination = if sealed {
                below.strip_suffix(secret::SUFFIX).unwrap_or(&below)
            } else {
                &below
            };
            ManagedFile {
                source: relative(path),
                destination: destination.to_owned(),
                sealed,
            }
        })
        .collect()
}

/// Returns the path of `path` within the `home/` tree it sits in below `dir`. Components before
/// the tree group, and are skipped.
fn home_of(dir: &Path, path: &Path) -> Option<String> {
    let below = path.strip_prefix(dir).ok()?;
    let mut components = below.components();
    components
        .by_ref()
        .find(|component| is_home(component.as_os_str()))?;
    Some(components.as_path().to_string_lossy().into_owned())
}

/// Appends every regular file of `object`, at `path`, to `files`, sorted per directory. A link is
/// refused where it sits, because nix reads fragments and managed files as regular files.
fn walk(object: &FileSystemObject, path: &Path, files: &mut Vec<File>) -> Result<()> {
    match object {
        FileSystemObject::Directory(entries) => {
            for (name, entry) in entries {
                walk(entry, &path.join(name), files)?;
            }
        }
        FileSystemObject::Regular { .. } => files.push(File {
            path: path.to_owned(),
        }),
        FileSystemObject::Symlink { .. } => {
            return Err(Error::declared(format!(
                "expected a file or a directory, found the symbolic link `{}`",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Sets the regular file `contents` at `relative`, below `directory`, whose directories exist.
pub(crate) fn write_within(directory: &mut FileSystemObject, relative: &Path, contents: Vec<u8>) {
    let mut entries = directory;
    for name in relative.parent().into_iter().flat_map(Path::iter) {
        let FileSystemObject::Directory(children) = entries else {
            return;
        };
        let Some(child) = children.get_mut(name) else {
            return;
        };
        entries = child;
    }
    if let (FileSystemObject::Directory(children), Some(name)) = (entries, relative.file_name()) {
        children.insert(
            name.to_owned(),
            FileSystemObject::Regular {
                executable: false,
                contents,
            },
        );
    }
}

/// Returns an infra-relative path as the input writes it.
fn relative(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Returns the infra directory at `path` as nix's store models it, less what its ignore files
/// exclude: `.gitignore` and `.ignore` files, with git's semantics, at every depth below `path`.
/// Hidden files are kept, and every `.git` is left out.
///
/// # Errors
///
/// [`Error::Ignore`] when the walk or an ignore file fails, [`Error::Io`] when a file or a link
/// fails to read, and [`Error::Declared`] when the directory holds a file of another kind than a
/// regular file, a link or a directory.
///
/// # Examples
///
/// ```
/// use nix::FileSystemObject;
///
/// let infra = tempfile::tempdir()?;
/// std::fs::write(infra.path().join(".gitignore"), "result\n")?;
/// std::fs::write(infra.path().join("result"), "built")?;
/// let FileSystemObject::Directory(entries) = lock::directory(infra.path())? else {
///     unreachable!("a directory reads as one");
/// };
/// assert_eq!(entries.keys().collect::<Vec<_>>(), [".gitignore"]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// Public for `tests/lock.rs`, which reads a fixture's tree as the lock does.
pub fn directory(path: impl AsRef<Path>) -> Result<FileSystemObject> {
    let path = path.as_ref();
    let mut root = BTreeMap::new();
    let walk = WalkBuilder::new(path)
        .hidden(false)
        .parents(false)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();
    for entry in walk {
        let entry = entry?;
        let Ok(relative) = entry.path().strip_prefix(path) else {
            continue;
        };
        let Some(name) = relative.file_name() else {
            continue;
        };
        let kind = entry.file_type().expect("a walked entry has a type");
        let object = if kind.is_dir() {
            FileSystemObject::Directory(BTreeMap::new())
        } else if kind.is_symlink() {
            FileSystemObject::Symlink {
                target: fs_err::read_link(entry.path())?,
            }
        } else if kind.is_file() {
            FileSystemObject::Regular {
                executable: entry.metadata()?.permissions().mode() & 0o100 != 0,
                contents: fs_err::read(entry.path())?,
            }
        } else {
            return Err(Error::declared(format!(
                "expected a file, a link or a directory, found the {} `{}`",
                kind_of(kind),
                entry.path().display()
            )));
        };
        let parent = relative.parent().unwrap_or(Path::new(""));
        let entries = parent
            .iter()
            .fold(&mut root, |entries, name| match entries.get_mut(name) {
                Some(FileSystemObject::Directory(entries)) => entries,
                _ => unreachable!("the walk yields a directory before what it holds"),
            });
        entries.insert(OsString::from(name), object);
    }
    Ok(FileSystemObject::Directory(root))
}

/// Returns what a directory entry is, for a refusal that names it.
fn kind_of(kind: std::fs::FileType) -> &'static str {
    use std::os::unix::fs::FileTypeExt as _;

    if kind.is_fifo() {
        "named pipe"
    } else if kind.is_socket() {
        "socket"
    } else if kind.is_block_device() {
        "block device"
    } else if kind.is_char_device() {
        "character device"
    } else {
        "special file"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("directories");
        std::fs::write(path, body).expect("a file");
    }

    #[test]
    fn group_imports_its_fragments_and_a_leaf_itself() {
        let infra = tempfile::tempdir().expect("a directory");
        write(infra.path(), "programs/shell/tmux.nix", "{ }\n");
        write(infra.path(), "programs/shell/zsh/default.nix", "{ }\n");
        write(infra.path(), "programs/shell/zsh/home/.zshrc", "z\n");
        write(infra.path(), "settings/base/default.nix", "{ }\n");
        let directory = directory(infra.path()).expect("the directory");
        let shell = contents(&directory, Root::Programs, "shell").expect("the import");
        assert_eq!(
            shell.modules,
            ["programs/shell/tmux.nix", "programs/shell/zsh"]
        );
        assert_eq!(shell.files.len(), 1);
        assert_eq!(shell.files[0].home(), "~/.zshrc");
        let base = contents(&directory, Root::Settings, "base").expect("the import");
        assert_eq!(base.modules, ["settings/base"]);
    }

    // A file lands at its position in its `home/` tree, wherever the tree sits, and a sealed
    // file's name loses its suffix; a file named `.secret` alone lands as it is.
    #[test]
    fn destination_is_the_home_trees_position() {
        let infra = tempfile::tempdir().expect("a directory");
        write(infra.path(), "settings/base/git/home/.gitconfig", "[]\n");
        write(
            infra.path(),
            "settings/base/home/.config/token.secret",
            "sealed\n",
        );
        write(infra.path(), "settings/base/home/.secret", "plain\n");
        write(infra.path(), "settings/base/root/etc/issue", "012\n");
        let base = contents(
            &directory(infra.path()).expect("the directory"),
            Root::Settings,
            "base",
        )
        .expect("the import");
        let managed: Vec<_> = base
            .files
            .iter()
            .map(|file| (file.source.as_str(), file.home(), file.sealed))
            .collect();
        assert_eq!(
            managed,
            [
                (
                    "settings/base/git/home/.gitconfig",
                    "~/.gitconfig".into(),
                    false
                ),
                (
                    "settings/base/home/.config/token.secret",
                    "~/.config/token".into(),
                    true
                ),
                ("settings/base/home/.secret", "~/.secret".into(), false),
            ]
        );
    }

    #[test]
    fn link_anywhere_in_an_import_is_refused() {
        let infra = tempfile::tempdir().expect("a directory");
        write(infra.path(), "programs/dev/default.nix", "{ }\n");
        let at = infra.path().join("programs/dev/linked");
        std::os::unix::fs::symlink("/dev/null", &at).expect("a link");
        let refusal = contents(
            &directory(infra.path()).expect("the directory"),
            Root::Programs,
            "dev",
        )
        .expect_err("a link");
        assert!(
            refusal.to_string().contains("found the symbolic link"),
            "{refusal}"
        );
    }

    #[test]
    fn absent_import_names_its_root() {
        let infra = tempfile::tempdir().expect("a directory");
        let refusal = contents(
            &directory(infra.path()).expect("the directory"),
            Root::Programs,
            "ghost",
        )
        .expect_err("absent");
        assert!(
            refusal
                .to_string()
                .contains("`ghost` at the top level of programs/"),
            "{refusal}"
        );
    }
}
