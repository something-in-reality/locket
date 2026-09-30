//! The data repo's tree, and the walk over it: one selection under one root
//! becomes the modules nix imports, the packages it resolves by name, the
//! files it places, and a content hash over the whole of it. The walk is done
//! once and in Rust, so nix reads the result and walks nothing.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::error::{Error, Result};
use crate::hash::field;
use crate::secret::SECRET;
use crate::selection::{Destination, Placement, Selection};
use protocol::Hash;

/// One of the data repo's three roots.
///
/// A selection names a directory at the top level of one of them, and the root
/// decides what the selection means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Root {
    /// `features/`: what a host does.
    Features,
    /// `settings/`: how a host is configured.
    Settings,
    /// `users/`: who a host carries.
    Users,
}

impl Root {
    /// Every root, in placement order.
    pub const ALL: [Root; 3] = [Root::Features, Root::Settings, Root::Users];

    /// Returns the directory the root is, at the data repo's top level.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Root::Features => "features",
            Root::Settings => "settings",
            Root::Users => "users",
        }
    }

    /// Returns the package a leaf under this root names: the one place an
    /// [`Item::Package`] is made.
    ///
    /// The convention is `features/`' own: `pkgs.<name>` joins the host's
    /// environment.
    fn package(self, name: &str) -> Option<Item> {
        (self == Root::Features).then(|| Item::Package(name.to_string()))
    }
}

impl fmt::Display for Root {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

/// A top-level name in one of the three roots.
///
/// Selection is top-level only: a path below the root would compose an unnamed
/// set, so it is refused by naming the rule that replaces it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct RootName(String);

impl RootName {
    /// Returns the name as the selection spells it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RootName {
    type Error = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the name is not a top-level name of lowercase
    /// letters, digits and dashes.
    fn try_from(s: String) -> Result<Self> {
        let plain = !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if plain {
            return Ok(RootName(s));
        }
        Err(Error::Value {
            expected: if s.contains('/') {
                "a top-level selection name; a nested path composes an unnamed set"
            } else {
                "a selection name of lowercase letters, digits and dashes"
            },
            found: s,
        })
    }
}

impl std::str::FromStr for RootName {
    type Err = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the name is not a top-level name of lowercase
    /// letters, digits and dashes.
    fn from_str(s: &str) -> Result<Self> {
        RootName::try_from(s.to_owned())
    }
}

impl fmt::Display for RootName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `pad`, not `write_str`, so width and alignment flags apply.
        f.pad(&self.0)
    }
}

// `Ord` orders as the inner `str`, so a `BTreeMap<RootName, _>` can be indexed
// by `&str` without allocating.
impl std::borrow::Borrow<str> for RootName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

/// A placement tree, carried by a selection at any depth.
///
/// A `home/` tree places below each carrying user's home, a `root/` tree at the
/// filesystem root.
///
/// Everything else a selection holds is module or implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tree {
    /// `home/`: placed below each carrying user's home.
    Home,
    /// `root/`: placed at the filesystem root.
    Root,
}

impl Tree {
    /// Both trees, in the grammar's order.
    pub(crate) const ALL: [Tree; 2] = [Tree::Home, Tree::Root];

    /// Returns the directory name that marks the tree.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Tree::Home => "home",
            Tree::Root => "root",
        }
    }

    /// Returns the tree a path component marks: the one reading of a
    /// component as a tree, taken by the walk and by [`tree_of`].
    pub(crate) fn from_name(name: &OsStr) -> Option<Tree> {
        Tree::ALL
            .into_iter()
            .find(|tree| name == OsStr::new(tree.as_str()))
    }
}

/// The extension `import` resolves a fragment by.
const NIX: &str = ".nix";

/// The fragment `import <dir>` resolves a directory through.
const DEFAULT: &str = "default.nix";

/// The derivation context of a selection's content hash.
///
/// A hash moves when the selection's bytes or paths move, and never otherwise.
const SELECTION: &str = "belmont lock v1 selection";

/// Walks `root/name` under `repo`, as `host` selects it: its modules, its
/// packages, its placements and its hash.
///
/// Deterministic in the tree alone, so the verifier recomputes every field of
/// this from a checkout. `host` is the one that names the selection first,
/// and the one a refusal reports against.
pub(crate) fn selection(
    repo: &Path,
    host: &identity::Name,
    root: Root,
    name: &RootName,
) -> Result<Selection> {
    let dir = repo.join(root.as_str()).join(name.as_str());
    if !dir.is_dir() {
        return Err(Error::declared(format!(
            "host `{host}`: expected a directory `{name}` at the top level of {root}/, found none"
        )));
    }
    // One walk of the selection, every file read once: the hash, the module
    // grammar and the placements are three readings of the one list.
    let (files, hash) = walk(repo, &dir)?;
    let (mut modules, mut packages) = (Vec::new(), Vec::new());
    for item in items(repo, &dir, name.as_str(), root, &files)? {
        match item {
            Item::Module(path) => modules.push(path),
            Item::Package(name) => packages.push(name),
        }
    }
    Ok(Selection {
        hash,
        modules,
        packages,
        files: placements(repo, &dir, &files)?,
    })
}

/// One file of a selection, as the walk read it.
#[derive(Debug)]
struct File {
    /// Where it sits, under the data repo.
    path: PathBuf,
    /// Whether its bytes hold nothing to import.
    empty: bool,
}

/// What the walk classifies a selection's tree to.
///
/// A module nix imports, tree-relative, or a package name nix resolves against
/// `pkgs`.
///
/// A [`Selection`]'s two lists are these, partitioned.
#[derive(Debug)]
enum Item {
    /// A `.nix` fragment or leaf directory, tree-relative.
    Module(String),
    /// A package name nix resolves against `pkgs`.
    Package(String),
}

/// Classifies `dir` and everything below it nix reads, in walk order.
///
/// The structural rule, held at any depth: a directory whose only `.nix` is
/// `default.nix` (or none at all) is a leaf and takes its own name; one
/// holding several is a group, importing every fragment it holds and walking
/// every subdirectory. A leaf's subdirectories are implementation, its
/// `default.nix` importing what it wants. `home/` and `root/` are placement
/// wherever they sit.
fn items(repo: &Path, dir: &Path, name: &str, root: Root, files: &[File]) -> Result<Vec<Item>> {
    let (fragments, subdirs) = children(dir, files);
    let leaf = fragments.iter().all(|file| named(&file.path) == DEFAULT);

    let mut found = Vec::new();
    for file in &fragments {
        if file.empty {
            // An empty fragment imports to nothing. Under features/ a named
            // one is the package declaration and the whole of what it holds.
            let fragment = named(&file.path);
            if fragment != DEFAULT {
                found.extend(root.package(fragment.trim_end_matches(NIX)));
            }
        } else if leaf {
            // The directory is what nix imports: `import <dir>` resolves the
            // `default.nix` this is.
            found.push(Item::Module(relative(repo, dir)?));
        } else {
            found.push(Item::Module(relative(repo, &file.path)?));
        }
    }
    if leaf {
        found.extend(root.package(name));
        return Ok(found);
    }
    for (subdir, below) in subdirs {
        found.extend(items(repo, &subdir, &named(&subdir), root, below)?);
    }
    Ok(found)
}

/// Returns the `.nix` fragments `dir` holds and the subdirectories below it,
/// each with the files it holds, in the walk's sorted order.
///
/// The walk yields a directory's files in one run, so a subdirectory is the
/// slice of `files` sharing its name. A directory holding no file at any depth
/// is not representable in git and is not a subdirectory here. Placement trees
/// sit outside the module grammar, so they are skipped; [`placements`] reads
/// the same list for them.
fn children<'a>(dir: &Path, files: &'a [File]) -> (Vec<&'a File>, Vec<(PathBuf, &'a [File])>) {
    let (mut fragments, mut subdirs) = (Vec::new(), Vec::new());
    for below in files.chunk_by(|a, b| child_of(dir, a) == child_of(dir, b)) {
        let name = child_of(dir, &below[0]);
        if Tree::from_name(name).is_some() {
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

/// Returns the component of `file` directly below `dir`: a file's own name, or
/// the subdirectory that leads to it.
fn child_of<'a>(dir: &Path, file: &'a File) -> &'a OsStr {
    file.path
        .strip_prefix(dir)
        .expect("the walk yields paths below the selection")
        .iter()
        .next()
        .expect("a path below the selection has a first component")
}

/// Returns a path's final component, as the walk names it.
fn named(path: &Path) -> Cow<'_, str> {
    path.file_name().unwrap_or_default().to_string_lossy()
}

/// Returns every file the selection places, in walk order: a `home/` tree at
/// `~`, a `root/` tree at `/`.
///
/// Which users a `~` is expanded for is the host's, so the placement carries
/// the destination the tree states and nothing else.
fn placements(repo: &Path, dir: &Path, files: &[File]) -> Result<Vec<Placement>> {
    files
        .iter()
        .filter_map(|file| tree_of(dir, &file.path).map(|(tree, sub)| (&file.path, tree, sub)))
        .map(|(path, tree, sub)| {
            let secret = path.extension().is_some_and(|x| x == SECRET);
            let placed = sub
                .strip_suffix(&format!(".{SECRET}"))
                .unwrap_or(&sub)
                .to_string();
            Ok(Placement {
                src: relative(repo, path)?,
                destination: match tree {
                    Tree::Home => Destination::Home(placed),
                    Tree::Root => Destination::Absolute(placed),
                },
                secret,
            })
        })
        .collect()
}

/// Returns the placement tree `path` belongs to and its path within it, or
/// `None` for files outside any tree.
///
/// Modules, and whatever else a selection carries, sit outside any tree.
/// Components before the tree are grouping (`git/home/…`), skipped. Pure in
/// the paths, so it answers for a file that does not exist yet.
pub(crate) fn tree_of(dir: &Path, path: &Path) -> Option<(Tree, String)> {
    let rel = path.strip_prefix(dir).ok()?;
    let mut comps = rel.components();
    let tree = comps
        .by_ref()
        .find_map(|c| Tree::from_name(c.as_os_str()))?;
    Some((tree, comps.as_path().to_string_lossy().into_owned()))
}

/// Walks `dir` once: every file below it, sorted per directory and
/// deterministic, with the selection's content hash over their paths and
/// bytes.
///
/// The selection's one classification: a file is the selection's and is read
/// here, a directory is descended, and everything else is refused where it
/// sits. Nix reads neither a fragment nor a placed file through a link, and a
/// hash that skipped one would claim to cover a file it never read.
///
/// Pure Rust and pure in the tree: authoring computes the hash without nix,
/// and the verifier recomputes it identically.
fn walk(repo: &Path, dir: &Path) -> Result<(Vec<File>, Hash)> {
    let mut hasher = blake3::Hasher::new_derive_key(SELECTION);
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
        let bytes = fs_err::read(&path)?;
        field(&mut hasher, relative(repo, &path)?.as_bytes());
        field(&mut hasher, &bytes);
        files.push(File {
            path,
            empty: bytes.trim_ascii().is_empty(),
        });
    }
    Ok((files, Hash::from(*hasher.finalize().as_bytes())))
}

/// Returns what a directory entry is, for a refusal that names it.
fn kind_of(kind: std::fs::FileType) -> &'static str {
    use std::os::unix::fs::FileTypeExt;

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

/// Returns a path as the lock writes it: relative to the data repo, forward
/// slashes.
fn relative(repo: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(repo)
        .map_err(|_| {
            Error::declared(format!(
                "expected a path under {}, found {}",
                repo.display(),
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
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn select(repo: &Path, root: Root, name: &str) -> Result<Selection> {
        let host = "dev-3".parse().unwrap();
        selection(repo, &host, root, &name.parse().unwrap())
    }

    #[test]
    fn group_imports_its_fragments_and_a_leaf_names_itself() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/shell/tmux.nix", "{ }\n");
        write(repo.path(), "features/shell/zsh/default.nix", "{ }\n");
        write(repo.path(), "features/shell/eza.nix", "\n");
        write(repo.path(), "features/shell/zsh/home/.zshrc", "z\n");

        let shell = select(repo.path(), Root::Features, "shell").unwrap();
        assert_eq!(
            shell.modules,
            ["features/shell/tmux.nix", "features/shell/zsh"]
        );
        // The empty fragment is the package declaration; the leaf directory is
        // a package by its own name.
        assert_eq!(shell.packages, ["eza", "zsh"]);
        assert_eq!(shell.files.len(), 1);
        assert_eq!(shell.files[0].destination.to_string(), "~/.zshrc");
    }

    // A group imports every fragment it holds before it walks a subdirectory,
    // whatever the two sort to, so the lock's module list is stable.
    #[test]
    fn a_group_lists_its_fragments_before_its_subdirectories() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/mixed/alpha/default.nix", "{ }\n");
        write(repo.path(), "features/mixed/beta.nix", "{ }\n");
        write(repo.path(), "features/mixed/zulu.nix", "{ }\n");
        let mixed = select(repo.path(), Root::Features, "mixed").unwrap();
        assert_eq!(
            mixed.modules,
            [
                "features/mixed/beta.nix",
                "features/mixed/zulu.nix",
                "features/mixed/alpha",
            ]
        );
        assert_eq!(mixed.packages, ["alpha"]);
    }

    #[test]
    fn selection_of_nothing_but_a_package_holds_no_module() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/hello/home/.hello", "hi\n");
        let hello = select(repo.path(), Root::Features, "hello").unwrap();
        assert!(hello.modules.is_empty());
        assert_eq!(hello.packages, ["hello"]);
    }

    #[test]
    fn package_convention_is_features_alone() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "settings/base/default.nix", "{ }\n");
        write(repo.path(), "users/dyl/default.nix", "{ }\n");
        for (root, name) in [(Root::Settings, "base"), (Root::Users, "dyl")] {
            let selected = select(repo.path(), root, name).unwrap();
            assert!(selected.packages.is_empty(), "{root}/{name}");
            assert_eq!(selected.modules, [format!("{root}/{name}")]);
        }
    }

    // A leaf's subdirectories are implementation. Its `default.nix` imports
    // what it wants, and the walk does not reach past it.
    #[test]
    fn leafs_subtree_is_its_own_business() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "settings/base/default.nix", "{ }\n");
        write(repo.path(), "settings/base/parts/extra.nix", "{ }\n");
        let base = select(repo.path(), Root::Settings, "base").unwrap();
        assert_eq!(base.modules, ["settings/base"]);
    }

    // Placement is by tree position: `home/` at `~`, `root/` at `/`, the sealed
    // suffix off the destination and kept in the source.
    #[test]
    fn placement_is_the_trees_position() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "settings/base/root/etc/issue", "012\n");
        write(repo.path(), "settings/base/git/home/.gitconfig", "[]\n");
        write(
            repo.path(),
            "settings/base/root/var/lib/secrets/token.secret",
            "sealed\n",
        );
        let base = select(repo.path(), Root::Settings, "base").unwrap();
        let placed: Vec<(&str, String, bool)> = base
            .files
            .iter()
            .map(|f| (f.src.as_str(), f.destination.to_string(), f.secret))
            .collect();
        assert_eq!(
            placed,
            [
                (
                    "settings/base/git/home/.gitconfig",
                    "~/.gitconfig".into(),
                    false
                ),
                ("settings/base/root/etc/issue", "/etc/issue".into(), false),
                (
                    "settings/base/root/var/lib/secrets/token.secret",
                    "/var/lib/secrets/token".into(),
                    true
                ),
            ]
        );
    }

    #[test]
    fn hash_is_the_selections_content() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/dev/default.nix", "{ }\n");
        let first = select(repo.path(), Root::Features, "dev").unwrap().hash;

        write(repo.path(), "features/dev/default.nix", "{ x = 1; }\n");
        let edited = select(repo.path(), Root::Features, "dev").unwrap().hash;
        assert_ne!(first, edited);

        write(repo.path(), "features/dev/default.nix", "{ }\n");
        assert_eq!(
            select(repo.path(), Root::Features, "dev").unwrap().hash,
            first
        );

        // A file added to the selection is part of it, wherever it sits.
        write(repo.path(), "features/dev/home/.gitconfig", "[]\n");
        assert_ne!(
            select(repo.path(), Root::Features, "dev").unwrap().hash,
            first
        );
    }

    #[test]
    fn selections_paths_are_part_of_its_hash() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/one/default.nix", "{ }\n");
        write(repo.path(), "features/two/default.nix", "{ }\n");
        assert_ne!(
            select(repo.path(), Root::Features, "one").unwrap().hash,
            select(repo.path(), Root::Features, "two").unwrap().hash
        );
    }

    #[test]
    fn absent_selection_names_its_root() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join("features")).unwrap();
        let err = select(repo.path(), Root::Features, "ghost")
            .unwrap_err()
            .to_string();
        assert!(err.contains("`ghost`"), "{err}");
        assert!(err.contains("features/"), "{err}");
    }

    // Nix reads neither a fragment nor a subtree through a link, and a hash
    // that skipped one would claim to cover a file it never read. The walk
    // refuses a link wherever the selection holds it, and names the path it
    // sits at: two links sharing a basename are two refusals.
    #[test]
    fn link_anywhere_in_a_selection_is_refused() {
        for link in ["linked", "home/.zshrc-link", "root/etc/issue-link"] {
            let repo = tempfile::tempdir().unwrap();
            write(repo.path(), "features/dev/default.nix", "{ }\n");
            write(repo.path(), "features/dev/home/.zshrc", "z\n");
            write(repo.path(), "features/dev/root/etc/issue", "012\n");
            let at = repo.path().join("features/dev").join(link);
            std::os::unix::fs::symlink("/dev/null", &at).unwrap();
            let err = select(repo.path(), Root::Features, "dev").unwrap_err();
            let said = err.to_string();
            assert!(said.contains("found the symbolic link"), "{link}: {said}");
            assert!(said.contains(&at.display().to_string()), "{link}: {said}");
        }
    }

    // Everything the walk cannot read as a file is refused as what it is, so a
    // refusal names the thing an operator has to go and look at.
    #[test]
    fn entry_that_is_no_file_is_refused_as_what_it_is() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/dev/default.nix", "{ }\n");
        let at = repo.path().join("features/dev/home/.socket");
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        let _bound = std::os::unix::net::UnixListener::bind(&at).unwrap();
        let err = select(repo.path(), Root::Features, "dev")
            .unwrap_err()
            .to_string();
        assert!(err.contains("found the socket"), "{err}");
        assert!(err.contains(&at.display().to_string()), "{err}");
    }
}
