//! The declaration's directory, read as nix's store models it, and the walk over it: each
//! directory a host imports becomes the modules nix imports and the files it manages. The walk runs
//! once, in Rust, and nix reads its result as given.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::ops::Index;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use identity::UserName;
use ignore::WalkBuilder;
use nix::FileSystemObject;
use serde::Deserialize;
use strum::{Display, EnumString, IntoStaticStr};

use crate::error::{Error, Result};
use crate::secret;

/// One of the declaration's two directories a host imports from, each spelled as its directory.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display, EnumString, IntoStaticStr,
)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum Root {
    /// `modules/`: the modules a host lists.
    Modules,
    /// `users/`: the users a host carries.
    Users,
}

/// A module's name, a directory at the top level of `modules/`: lowercase letters, digits and
/// dashes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct ModuleName(String);

impl ModuleName {
    /// Returns the name as the host lists it.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ModuleName {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        let plain = !text.is_empty()
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if plain {
            Ok(ModuleName(text))
        } else {
            Err(Error::value(
                "a module's name, a directory of modules/: lowercase letters, digits and dashes",
                text,
            ))
        }
    }
}

/// The tree of managed files, at any depth of an import: `home/`, which lands below each carrying
/// user's home. A module's store copy leaves it out, as `lib.compose` reads it from the host's
/// configuration.
pub const HOME: &str = "home";

/// Returns whether a path component names the `home/` tree.
fn is_home(component: &OsStr) -> bool {
    component == HOME
}

/// One directory a host imports: a module or a user, named, which must exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Import<'a> {
    /// `modules/<name>`: a module the host lists.
    Module(&'a ModuleName),
    /// `users/<name>`: a user the host carries.
    User(&'a UserName),
}

impl<'a> Import<'a> {
    /// Returns the directory's declaration-relative path.
    pub(crate) fn path(&self) -> PathBuf {
        let (root, below): (Root, &str) = match self {
            Import::Module(name) => (Root::Modules, name.as_str()),
            Import::User(user) => (Root::Users, user.as_str()),
        };
        Path::new(<&str>::from(root)).join(below)
    }

    /// Returns the users that carry the directory's `home/` files, of `users`, the host's: a
    /// user's own directory is carried by that user, every module by every user of the host.
    pub(crate) fn users(&self, users: &'a [UserName]) -> &'a [UserName] {
        match self {
            Import::User(user) => std::slice::from_ref(*user),
            Import::Module(_) => users,
        }
    }
}

impl fmt::Display for Import<'_> {
    /// Writes the directory's declaration-relative path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.path().to_string_lossy())
    }
}

/// Every directory a cluster's hosts import, walked once, by path.
#[derive(Debug, Default)]
pub(crate) struct Imports(BTreeMap<PathBuf, Contents>);

impl Imports {
    /// Walks each of `imports` within `declaration`, the declaration's directory, that is yet to
    /// be walked, and keeps it.
    pub(crate) fn walk<'a>(
        &mut self,
        declaration: &FileSystemObject,
        imports: impl IntoIterator<Item = Import<'a>>,
    ) -> Result<()> {
        for import in imports {
            let path = import.path();
            if self.0.contains_key(&path) {
                continue;
            }
            let walked = match within(declaration, &path) {
                Some(FileSystemObject::Directory(entries)) => contents(entries.iter(), &path)?,
                _ => {
                    return Err(Error::declared(format!("directory `{import}` not found")));
                }
            };
            self.0.insert(path, walked);
        }
        Ok(())
    }
}

impl Index<Import<'_>> for Imports {
    type Output = Contents;

    /// Returns the contents of `import`.
    ///
    /// # Panics
    ///
    /// Panics when the walk covered no such import.
    fn index(&self, import: Import<'_>) -> &Contents {
        &self.0[&import.path()]
    }
}

/// What one import holds, walked: the modules nix imports, and the files it manages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Contents {
    /// The `.nix` files, declaration-relative. A leaf is its directory.
    pub(crate) modules: Vec<String>,
    /// The files it manages, in walk order.
    pub(crate) files: Vec<ManagedFile>,
}

/// One managed file: its source in the declaration, and its path below the home of
/// each user that carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManagedFile {
    /// The file's declaration-relative path.
    pub(crate) source: String,
    /// Its path below a home, a sealed file's suffix off.
    pub(crate) path: String,
    /// Whether the source is sealed, a `.secret`.
    pub(crate) sealed: bool,
}

impl ManagedFile {
    /// Returns the path as the tree states it, `~/<path>`, the associated data a secret is rekeyed
    /// with.
    pub(crate) fn home(&self) -> String {
        format!("~/{}", self.path)
    }
}

/// Walks `entries`, those of the import at `dir`: its modules, as [`nested`] reads a directory,
/// and its managed files.
fn contents<'a>(
    entries: impl Iterator<Item = (&'a OsString, &'a FileSystemObject)>,
    dir: &Path,
) -> Result<Contents> {
    let mut files = Vec::new();
    for (name, entry) in entries {
        walk(entry, &dir.join(name), &mut files)?;
    }
    Ok(Contents {
        modules: nested(dir, &files),
        files: managed_files(dir, &files),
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

/// The extension `import` resolves a `.nix` file by.
const NIX: &str = ".nix";

/// The `.nix` file `import <dir>` resolves a directory through.
const DEFAULT_NIX: &str = "default.nix";

/// Returns the modules of `dir`, a set of modules, in walk order: each of its `.nix` files, and
/// each subdirectory as [`nested`] reads it. `home/` holds managed files wherever it sits.
fn group(dir: &Path, files: &[File]) -> Vec<String> {
    let (nix_files, subdirs) = children(dir, files);
    let mut found: Vec<String> = nix_files.iter().map(|file| relative(&file.path)).collect();
    for (subdir, below) in subdirs {
        found.extend(nested(&subdir, below));
    }
    found
}

/// Returns the modules of `dir`: the directory itself, one module, when its only `.nix` is
/// `default.nix`, which makes its other files and subdirectories its own implementation; else a
/// set of modules, as [`group`] reads it.
fn nested(dir: &Path, files: &[File]) -> Vec<String> {
    let (nix_files, _) = children(dir, files);
    if !nix_files.is_empty()
        && nix_files
            .iter()
            .all(|file| named(&file.path) == DEFAULT_NIX)
    {
        vec![relative(dir)]
    } else {
        group(dir, files)
    }
}

/// Returns the `.nix` files `dir` holds and the subdirectories below it, each with the files it
/// holds, in the walk's sorted order. `home/` trees are skipped; [`managed_files`] reads them.
fn children<'a>(dir: &Path, files: &'a [File]) -> (Vec<&'a File>, Vec<(PathBuf, &'a [File])>) {
    let (mut nix_files, mut subdirs) = (Vec::new(), Vec::new());
    for below in files.chunk_by(|a, b| child_of(dir, a) == child_of(dir, b)) {
        let name = child_of(dir, &below[0]);
        if is_home(name) {
            continue;
        }
        if below[0].path.parent() == Some(dir) {
            if named(&below[0].path).ends_with(NIX) {
                nix_files.push(&below[0]);
            }
        } else {
            subdirs.push((dir.join(name), below));
        }
    }
    (nix_files, subdirs)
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
/// suffix off its path.
fn managed_files(dir: &Path, files: &[File]) -> Vec<ManagedFile> {
    files
        .iter()
        .filter_map(|file| home_of(dir, &file.path).map(|below| (&file.path, below)))
        .map(|(path, below)| {
            let sealed = secret::sealed_stem(&named(path)).is_some();
            let in_home = if sealed {
                below.strip_suffix(secret::SUFFIX).unwrap_or(&below)
            } else {
                &below
            };
            ManagedFile {
                source: relative(path),
                path: in_home.to_owned(),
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
/// refused where it sits, because nix reads `.nix` files and managed files as regular files.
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
                "unsupported symbolic link `{}`",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Returns a declaration-relative path as the input writes it.
fn relative(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Returns the declaration at `path` as nix's store models it, less what its ignore
/// files exclude: `.gitignore` and `.ignore` files, with git's semantics, at every depth below
/// `path`. Hidden files are kept, and every `.git` is left out.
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
/// let infrastructure = tempfile::tempdir()?;
/// std::fs::write(infrastructure.path().join(".gitignore"), "result\n")?;
/// std::fs::write(infrastructure.path().join("result"), "built")?;
/// let FileSystemObject::Directory(entries) = declaration::directory(infrastructure.path())? else {
///     unreachable!("a directory reads as one");
/// };
/// assert_eq!(entries.keys().collect::<Vec<_>>(), [".gitignore"]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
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
                "unsupported {} `{}`",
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

    fn module(text: &str) -> ModuleName {
        ModuleName::try_from(text.to_owned()).expect("a module's name")
    }

    // Walks `imports` within `declaration`.
    fn walked(declaration: &Path, imports: &[Import<'_>]) -> Result<Imports> {
        let mut walked = Imports::default();
        walked.walk(
            &directory(declaration).expect("the directory"),
            imports.iter().copied(),
        )?;
        Ok(walked)
    }

    // An import is a set of modules: each `.nix` file at its top, and each subdirectory, which is
    // one module when its only `.nix` file is `default.nix`, else a set of its own.
    #[test]
    fn import_holds_its_nix_files_and_each_leaf_as_itself() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        write(infrastructure.path(), "modules/shell/default.nix", "{ }\n");
        write(infrastructure.path(), "modules/shell/tmux.nix", "{ }\n");
        write(
            infrastructure.path(),
            "modules/shell/zsh/default.nix",
            "{ }\n",
        );
        write(
            infrastructure.path(),
            "modules/shell/zsh/home/.zshrc",
            "z\n",
        );
        write(
            infrastructure.path(),
            "modules/shell/typst/default.nix",
            "{ }\n",
        );
        write(
            infrastructure.path(),
            "modules/shell/typst/tinymist.nix",
            "{ }\n",
        );
        write(
            infrastructure.path(),
            "modules/shell/firefox/default.nix",
            "{ }\n",
        );
        write(
            infrastructure.path(),
            "modules/shell/firefox/theme/manifest.json",
            "{}\n",
        );
        let shell = module("shell");
        let walked = walked(infrastructure.path(), &[Import::Module(&shell)]).expect("the walk");
        let contents = &walked[Import::Module(&shell)];
        assert_eq!(
            contents.modules,
            [
                "modules/shell/default.nix",
                "modules/shell/tmux.nix",
                "modules/shell/firefox",
                "modules/shell/typst/default.nix",
                "modules/shell/typst/tinymist.nix",
                "modules/shell/zsh",
            ]
        );
        assert_eq!(contents.files.len(), 1);
        assert_eq!(contents.files[0].home(), "~/.zshrc");
    }

    // An import's top follows the rule of every directory below it: whose only `.nix` file is
    // `default.nix` is one module, imported as its directory with its other files, and its `home/`
    // tree is managed as before.
    #[test]
    fn import_whose_only_nix_file_is_default_is_one_module() {
        let declaration = tempfile::tempdir().expect("a directory");
        write(declaration.path(), "modules/firefox/default.nix", "{ }\n");
        write(
            declaration.path(),
            "modules/firefox/settings.toml",
            "a = 1\n",
        );
        write(declaration.path(), "users/dyl/default.nix", "{ }\n");
        write(
            declaration.path(),
            "users/dyl/home/.config/token.secret",
            "x",
        );
        let firefox = module("firefox");
        let dyl: UserName = "dyl".parse().expect("a user name");
        let imports = [Import::Module(&firefox), Import::User(&dyl)];
        let walked = walked(declaration.path(), &imports).expect("the walk");
        assert_eq!(
            walked[Import::Module(&firefox)].modules,
            ["modules/firefox"]
        );
        let user = &walked[Import::User(&dyl)];
        assert_eq!(user.modules, ["users/dyl"]);
        assert_eq!(user.files[0].source, "users/dyl/home/.config/token.secret");
        assert_eq!(user.files[0].home(), "~/.config/token");
    }

    // A module and a user must exist, and each names its directory when absent.
    #[test]
    fn absent_module_or_user_is_refused() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let ghost = module("ghost");
        let refusal = walked(infrastructure.path(), &[Import::Module(&ghost)]).expect_err("absent");
        assert!(
            refusal
                .to_string()
                .contains("directory `modules/ghost` not found"),
            "{refusal}"
        );
        let user: UserName = "sam".parse().expect("a user's name");
        let refusal = walked(infrastructure.path(), &[Import::User(&user)]).expect_err("absent");
        assert!(refusal.to_string().contains("`users/sam`"), "{refusal}");
    }

    // A module's name is one directory of modules/.
    #[test]
    fn module_name_is_one_directory() {
        for text in ["apps/alt", "", "Apps", "a_b"] {
            let refusal = ModuleName::try_from(text.to_owned()).expect_err(text);
            assert!(matches!(refusal, Error::Value { .. }), "{text}: {refusal}");
        }
    }

    // A file lands at its position in its `home/` tree, wherever the tree sits, and a sealed
    // file's name loses its suffix; a file named `.secret` alone lands as it is.
    #[test]
    fn path_is_the_home_trees_position() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let base = module("base");
        write(
            infrastructure.path(),
            "modules/base/git/home/.gitconfig",
            "[]\n",
        );
        write(
            infrastructure.path(),
            "modules/base/home/.config/token.secret",
            "sealed\n",
        );
        write(
            infrastructure.path(),
            "modules/base/home/.secret",
            "plain\n",
        );
        let walked = walked(infrastructure.path(), &[Import::Module(&base)]).expect("the walk");
        let managed: Vec<_> = walked[Import::Module(&base)]
            .files
            .iter()
            .map(|file| (file.source.as_str(), file.home(), file.sealed))
            .collect();
        assert_eq!(
            managed,
            [
                (
                    "modules/base/git/home/.gitconfig",
                    "~/.gitconfig".into(),
                    false
                ),
                (
                    "modules/base/home/.config/token.secret",
                    "~/.config/token".into(),
                    true
                ),
                ("modules/base/home/.secret", "~/.secret".into(), false),
            ]
        );
    }

    #[test]
    fn link_anywhere_in_an_import_is_refused() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        write(infrastructure.path(), "modules/dev/default.nix", "{ }\n");
        let at = infrastructure.path().join("modules/dev/linked");
        std::os::unix::fs::symlink("/dev/null", &at).expect("a link");
        let dev = module("dev");
        let refusal = walked(infrastructure.path(), &[Import::Module(&dev)]).expect_err("a link");
        assert!(
            refusal.to_string().contains("unsupported symbolic link"),
            "{refusal}"
        );
    }
}
