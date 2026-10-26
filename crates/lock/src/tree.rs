//! The data repository's tree, and the walk over it: one selection under one root becomes the
//! modules nix imports, the packages it resolves by name, and the files it places. The walk runs
//! once, in Rust, and nix reads its result as given.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::ops::Index;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use strum::{Display, EnumString, IntoStaticStr};
use walkdir::WalkDir;

use crate::error::{Error, Result};
use crate::host::Selected;
use crate::intake;

/// One of the data repository's three roots. A selection names a directory at the top level of
/// one of them, and the root decides what the selection means. Each is spelled as its directory.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Display, EnumString, IntoStaticStr,
)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum Root {
    /// `features/`: what a host does.
    Features,
    /// `settings/`: how a host is configured.
    Settings,
    /// `users/`: who a host carries.
    Users,
}

impl Root {
    /// Returns the package a leaf under this root names: `features/` leaves are packages.
    fn package(self, name: &str) -> Option<Item> {
        (self == Root::Features).then(|| Item::Package(name.to_owned()))
    }
}

/// A top-level name in one of the three roots: lowercase letters, digits and dashes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct RootName(String);

impl RootName {
    /// Returns the name as the selection spells it.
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
            return Ok(RootName(text));
        }
        let expected = if text.contains('/') {
            "a top-level selection name; a nested path composes an unnamed set"
        } else {
            "a selection name of lowercase letters, digits and dashes"
        };
        Err(Error::value(expected, text))
    }
}

impl std::str::FromStr for RootName {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        RootName::try_from(text.to_owned())
    }
}

impl fmt::Display for RootName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

/// A placement tree, at any depth of a selection: `home/` places below each carrying user's home,
/// `root/` at the filesystem root. Each is spelled as its directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum Tree {
    /// `home/`.
    Home,
    /// `root/`.
    Root,
}

impl Tree {
    /// Returns the tree a path component names.
    pub(crate) fn from_component(component: &OsStr) -> Option<Tree> {
        component.to_str()?.parse().ok()
    }
}

/// Every selection a cluster's hosts name, walked once, by root and name.
#[derive(Debug, Default)]
pub(crate) struct Selections(BTreeMap<Root, BTreeMap<String, Selection>>);

impl Selections {
    /// Walks each selection in `selected` below `repository` that is yet to be walked, and keeps
    /// it.
    pub(crate) fn walk<'a>(
        &mut self,
        repository: &Path,
        selected: impl IntoIterator<Item = Selected<'a>>,
    ) -> Result<()> {
        for Selected { root, name, .. } in selected {
            let walked = self.0.entry(root).or_default();
            if !walked.contains_key(name) {
                walked.insert(name.to_owned(), selection(repository, root, name)?);
            }
        }
        Ok(())
    }
}

impl Index<(Root, &str)> for Selections {
    type Output = Selection;

    /// Returns the selection `name` under `root`.
    ///
    /// # Panics
    ///
    /// Panics when the walk covered no such selection.
    fn index(&self, (root, name): (Root, &str)) -> &Selection {
        &self.0[&root][name]
    }
}

/// One selection of one root, walked: the modules nix imports, the packages it resolves by name,
/// and the files it places.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Selection {
    /// The `.nix` fragments, repository-relative. A leaf is its directory.
    pub(crate) modules: Vec<String>,
    /// The leaf-convention package names, under `features/` alone.
    pub(crate) packages: Vec<String>,
    /// The files the selection places, in walk order.
    pub(crate) files: Vec<Placement>,
}

/// One placed file: its source in the repository, and where the tree places it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placement {
    /// The file's repository-relative path.
    pub(crate) source: String,
    /// Where the tree places it, before a `~` is expanded onto the users that carry it.
    pub(crate) destination: Destination,
    /// Whether the source is sealed, a `.secret`.
    pub(crate) sealed: bool,
}

/// A placement's destination, one case per tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Destination {
    /// `~/<path>`: below every carrying user's home.
    Home(String),
    /// `/<path>`: one absolute path, owned by root.
    Absolute(String),
}

impl Destination {
    /// Returns the tree the destination came from.
    pub(crate) fn tree(&self) -> Tree {
        match self {
            Destination::Home(_) => Tree::Home,
            Destination::Absolute(_) => Tree::Root,
        }
    }
}

impl fmt::Display for Destination {
    /// Writes the destination as the tree states it: `~/<path>` or `/<path>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Destination::Home(path) => write!(f, "~/{path}"),
            Destination::Absolute(path) => write!(f, "/{path}"),
        }
    }
}

/// Returns whether a placement of `tree` under `root` lands on a host whose selection is carried
/// by users when `carried`: a `users/` selection and a `root/` tree always land, and a `home/`
/// tree elsewhere needs a user to carry it.
pub(crate) fn places(root: Root, tree: Tree, carried: bool) -> bool {
    root == Root::Users || carried || tree == Tree::Root
}

/// Walks `root/name` under `repository`: its modules, its packages and its placements.
fn selection(repository: &Path, root: Root, name: &str) -> Result<Selection> {
    let top: &'static str = root.into();
    let dir = repository.join(top).join(name);
    if !dir.is_dir() {
        return Err(Error::declared(format!(
            "expected a directory `{name}` at the top level of {root}/, found none"
        )));
    }
    let files = walk(&dir)?;
    let (mut modules, mut packages) = (Vec::new(), Vec::new());
    for item in items(repository, &dir, name, root, &files)? {
        match item {
            Item::Module(path) => modules.push(path),
            Item::Package(name) => packages.push(name),
        }
    }
    Ok(Selection {
        modules,
        packages,
        files: placements(repository, &dir, &files)?,
    })
}

/// One file of a selection, as the walk read it.
#[derive(Debug)]
struct File {
    /// Where it sits.
    path: PathBuf,
    /// Whether it is a `.nix` fragment whose bytes hold nothing to import.
    empty: bool,
}

/// What the walk classifies a selection's tree to.
#[derive(Debug)]
enum Item {
    /// A `.nix` fragment or a leaf directory, repository-relative.
    Module(String),
    /// A package name nix resolves against `pkgs`.
    Package(String),
}

/// The extension `import` resolves a fragment by.
const NIX: &str = ".nix";

/// The fragment `import <dir>` resolves a directory through.
const DEFAULT: &str = "default.nix";

/// Classifies `dir` and everything below it nix reads, in walk order.
///
/// A directory whose only `.nix` is `default.nix`, or that holds none, is a leaf and takes its own
/// name; one holding several is a group, importing every fragment and walking every subdirectory.
/// A leaf's subdirectories are its own implementation. `home/` and `root/` are placement wherever
/// they sit.
fn items(
    repository: &Path,
    dir: &Path,
    name: &str,
    root: Root,
    files: &[File],
) -> Result<Vec<Item>> {
    let (fragments, subdirs) = children(dir, files);
    let leaf = fragments.iter().all(|file| named(&file.path) == DEFAULT);

    let mut found = Vec::new();
    for file in &fragments {
        if file.empty {
            let fragment = named(&file.path);
            if fragment != DEFAULT {
                found.extend(root.package(fragment.trim_end_matches(NIX)));
            }
        } else if leaf {
            found.push(Item::Module(relative(repository, dir)?));
        } else {
            found.push(Item::Module(relative(repository, &file.path)?));
        }
    }
    if leaf {
        found.extend(root.package(name));
        return Ok(found);
    }
    for (subdir, below) in subdirs {
        found.extend(items(repository, &subdir, &named(&subdir), root, below)?);
    }
    Ok(found)
}

/// Returns the `.nix` fragments `dir` holds and the subdirectories below it, each with the files it
/// holds, in the walk's sorted order. Placement trees are skipped; [`placements`] reads them.
fn children<'a>(dir: &Path, files: &'a [File]) -> (Vec<&'a File>, Vec<(PathBuf, &'a [File])>) {
    let (mut fragments, mut subdirs) = (Vec::new(), Vec::new());
    for below in files.chunk_by(|a, b| child_of(dir, a) == child_of(dir, b)) {
        let name = child_of(dir, &below[0]);
        if Tree::from_component(name).is_some() {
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
        .expect("the walk yields paths below the selection")
        .iter()
        .next()
        .expect("a path below the selection has a first component")
}

/// Returns a path's final component.
fn named(path: &Path) -> Cow<'_, str> {
    path.file_name().unwrap_or_default().to_string_lossy()
}

/// Returns every file the selection places, in walk order: a `home/` tree at `~`, a `root/` tree
/// at `/`, a sealed file's suffix off its destination.
fn placements(repository: &Path, dir: &Path, files: &[File]) -> Result<Vec<Placement>> {
    files
        .iter()
        .filter_map(|file| tree_of(dir, &file.path).map(|(tree, below)| (&file.path, tree, below)))
        .map(|(path, tree, below)| {
            let sealed = intake::sealed_stem(&named(path)).is_some();
            let placed = if sealed {
                below.strip_suffix(intake::SUFFIX).unwrap_or(&below)
            } else {
                &below
            };
            Ok(Placement {
                source: relative(repository, path)?,
                destination: match tree {
                    Tree::Home => Destination::Home(placed.to_owned()),
                    Tree::Root => Destination::Absolute(placed.to_owned()),
                },
                sealed,
            })
        })
        .collect()
}

/// Returns the placement tree `path` sits in below `dir` and its path within it. Components before
/// the tree group, and are skipped.
fn tree_of(dir: &Path, path: &Path) -> Option<(Tree, String)> {
    let below = path.strip_prefix(dir).ok()?;
    let mut components = below.components();
    let tree = components
        .by_ref()
        .find_map(|component| Tree::from_component(component.as_os_str()))?;
    Some((tree, components.as_path().to_string_lossy().into_owned()))
}

/// Walks `dir`: every file below it, sorted per directory. A file is kept, a `.nix` fragment read,
/// a directory descended, and anything else refused where it sits, because nix reads fragments
/// and placed files as regular files.
fn walk(dir: &Path) -> Result<Vec<File>> {
    let mut files = Vec::new();
    for entry in WalkDir::new(dir).sort_by_file_name() {
        let entry = entry.map_err(std::io::Error::from)?;
        let kind = entry.file_type();
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            return Err(Error::declared(format!(
                "expected a file or a directory, found the {} `{}`",
                kind_of(kind),
                entry.path().display()
            )));
        }
        let path = entry.into_path();
        let empty = path.extension().is_some_and(|extension| extension == "nix")
            && fs_err::read(&path)?.trim_ascii().is_empty();
        files.push(File { path, empty });
    }
    Ok(files)
}

/// Returns what a directory entry is, for a refusal that names it.
fn kind_of(kind: std::fs::FileType) -> &'static str {
    use std::os::unix::fs::FileTypeExt as _;

    if kind.is_symlink() {
        "symbolic link"
    } else if kind.is_fifo() {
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

/// Returns `path` relative to the repository, as the input writes it.
fn relative(repository: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(repository)
        .map_err(|_| {
            Error::declared(format!(
                "expected a path under {}, found {}",
                repository.display(),
                path.display()
            ))
        })?
        .to_string_lossy()
        .into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("directories");
        std::fs::write(path, body).expect("a file");
    }

    fn select(repository: &Path, root: Root, name: &str) -> Result<Selection> {
        selection(repository, root, name)
    }

    #[test]
    fn group_imports_its_fragments_and_a_leaf_names_itself() {
        let repository = tempfile::tempdir().expect("a directory");
        write(repository.path(), "features/shell/tmux.nix", "{ }\n");
        write(repository.path(), "features/shell/zsh/default.nix", "{ }\n");
        write(repository.path(), "features/shell/eza.nix", "\n");
        write(repository.path(), "features/shell/zsh/home/.zshrc", "z\n");
        let shell = select(repository.path(), Root::Features, "shell").expect("the selection");
        assert_eq!(
            shell.modules,
            ["features/shell/tmux.nix", "features/shell/zsh"]
        );
        assert_eq!(shell.packages, ["eza", "zsh"]);
        assert_eq!(shell.files.len(), 1);
        assert_eq!(shell.files[0].destination.to_string(), "~/.zshrc");
    }

    // A file lands where its tree places it, and a sealed file's name loses its suffix; a file
    // named `.secret` alone is placed as it is.
    #[test]
    fn placement_is_the_trees_position() {
        let repository = tempfile::tempdir().expect("a directory");
        write(repository.path(), "settings/base/root/etc/issue", "012\n");
        write(
            repository.path(),
            "settings/base/git/home/.gitconfig",
            "[]\n",
        );
        write(
            repository.path(),
            "settings/base/root/var/lib/token.secret",
            "sealed\n",
        );
        write(
            repository.path(),
            "settings/base/root/etc/.secret",
            "plain\n",
        );
        let base = select(repository.path(), Root::Settings, "base").expect("the selection");
        let placed: Vec<_> = base
            .files
            .iter()
            .map(|file| {
                (
                    file.source.as_str(),
                    file.destination.to_string(),
                    file.sealed,
                )
            })
            .collect();
        assert_eq!(
            placed,
            [
                (
                    "settings/base/git/home/.gitconfig",
                    "~/.gitconfig".into(),
                    false
                ),
                (
                    "settings/base/root/etc/.secret",
                    "/etc/.secret".into(),
                    false
                ),
                ("settings/base/root/etc/issue", "/etc/issue".into(), false),
                (
                    "settings/base/root/var/lib/token.secret",
                    "/var/lib/token".into(),
                    true
                ),
            ]
        );
    }

    #[test]
    fn link_anywhere_in_a_selection_is_refused() {
        let repository = tempfile::tempdir().expect("a directory");
        write(repository.path(), "features/dev/default.nix", "{ }\n");
        let at = repository.path().join("features/dev/linked");
        std::os::unix::fs::symlink("/dev/null", &at).expect("a link");
        let refusal = select(repository.path(), Root::Features, "dev").expect_err("a link");
        assert!(
            refusal.to_string().contains("found the symbolic link"),
            "{refusal}"
        );
    }

    #[test]
    fn absent_selection_names_its_root() {
        let repository = tempfile::tempdir().expect("a directory");
        let refusal = select(repository.path(), Root::Features, "ghost").expect_err("absent");
        assert!(
            refusal
                .to_string()
                .contains("`ghost` at the top level of features/"),
            "{refusal}"
        );
    }
}
