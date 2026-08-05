//! The data repo's tree, and the walk over it: one selection under one root
//! becomes the modules nix imports, the packages it resolves by name, the
//! files it places, and a content hash over the whole of it. The walk is done
//! once and in Rust, so nix reads the result and walks nothing.

use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::Hash;
use crate::secret::SECRET;
use crate::selection::{Placement, Selection};

/// One of the data repo's three roots. A selection names a directory at the
/// top level of one of them, and the root decides what the selection means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Root {
    Features,
    Settings,
    Users,
}

impl Root {
    /// Every root, in placement order.
    pub const ALL: [Root; 3] = [Root::Features, Root::Settings, Root::Users];

    /// The directory the root is, at the data repo's top level.
    pub fn as_str(self) -> &'static str {
        match self {
            Root::Features => "features",
            Root::Settings => "settings",
            Root::Users => "users",
        }
    }

    /// Whether a leaf under this root names a package. The convention is
    /// `features/`' own: `pkgs.<name>` joins the host's environment.
    fn names_packages(self) -> bool {
        self == Root::Features
    }
}

impl fmt::Display for Root {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

/// A top-level name in one of the three roots. Selection is top-level only: a
/// path below the root would compose an unnamed set, so it is refused by
/// naming the rule that replaces it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct RootName(String);

impl RootName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RootName {
    type Error = anyhow::Error;

    fn try_from(s: String) -> Result<Self> {
        let plain = !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if plain {
            Ok(RootName(s))
        } else if s.contains('/') {
            bail!(
                "`{s}` is no selection: selection is top-level only — a nested path composes an \
                 unnamed set; make a named group in the tree whose default.nix imports what it \
                 wants"
            )
        } else {
            bail!("`{s}` is no selection: lowercase letters, digits and dashes");
        }
    }
}

impl std::str::FromStr for RootName {
    type Err = anyhow::Error;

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

/// A host's selections, each with the root that names it. The declaration and
/// the lock both hold the three lists, and every reader wants the one sequence.
pub(crate) fn selected<'a>(
    features: &'a [RootName],
    settings: &'a [RootName],
    users: &'a [RootName],
) -> impl Iterator<Item = (Root, &'a RootName)> {
    [
        (Root::Features, features),
        (Root::Settings, settings),
        (Root::Users, users),
    ]
    .into_iter()
    .flat_map(|(root, names)| names.iter().map(move |name| (root, name)))
}

/// The placement trees a selection may carry at any depth. Everything else it
/// holds is module or implementation.
const TREES: [&str; 2] = ["home", "root"];

/// The derivation context of a selection's content hash. A hash moves when the
/// selection's bytes or paths move, and never otherwise.
const SELECTION: &str = "belmont lock v1 selection";

/// Walk `root/name` under `repo`: its modules, its packages, its placements
/// and its hash. Deterministic in the tree alone — the verifier recomputes
/// every field of this from a checkout.
pub(crate) fn selection(repo: &Path, root: Root, name: &RootName) -> Result<Selection> {
    let dir = repo.join(root.as_str()).join(name.as_str());
    if !dir.is_dir() {
        bail!(
            "cluster.toml selects `{name}` and {root}/ holds no directory of that name; a \
             selection names a directory at the top level of its root — add {root}/{name}/, or \
             select a name that exists"
        );
    }
    let Fragments { modules, packages } = fragments(repo, &dir, name.as_str(), root)?;
    Ok(Selection {
        hash: content(repo, &dir)?,
        modules,
        packages,
        files: placements(repo, &dir)?,
    })
}

/// What a directory contributes to its selection: the fragments nix imports,
/// and the packages the leaf convention names.
#[derive(Default)]
struct Fragments {
    modules: Vec<String>,
    packages: Vec<String>,
}

impl FromIterator<Fragments> for Fragments {
    fn from_iter<I: IntoIterator<Item = Fragments>>(parts: I) -> Self {
        parts
            .into_iter()
            .fold(Fragments::default(), |mut all, part| {
                all.modules.extend(part.modules);
                all.packages.extend(part.packages);
                all
            })
    }
}

/// The structural rule, held at any depth: a directory whose only `.nix` is
/// `default.nix` (or none at all) is a leaf and takes its own name; one
/// holding several is a group, importing every fragment it holds and walking
/// every subdirectory. A leaf's subdirectories are implementation, its
/// `default.nix` importing what it wants. `home/` and `root/` are placement
/// wherever they sit.
///
/// Under `features/` a leaf's name is a package: `pkgs.<name>` is added to the
/// host's environment. An empty `.nix` names one too — it declares the package
/// and nothing else, so there is nothing to import.
fn fragments(repo: &Path, dir: &Path, name: &str, root: Root) -> Result<Fragments> {
    let Entries { nix, subdirs } = Entries::read(dir)?;
    let leaf = nix.iter().all(|fragment| fragment.name == "default.nix");

    let mut here = Fragments::default();
    for fragment in &nix {
        if empty(&fragment.path)? {
            // An empty fragment imports to nothing. Under features/ it is the
            // package declaration; anywhere else it declares nothing at all.
            if root.names_packages() && fragment.name != "default.nix" {
                here.packages
                    .push(fragment.name.trim_end_matches(".nix").to_string());
            }
        } else if leaf {
            // The directory is what nix imports: `import <dir>` resolves the
            // `default.nix` this is.
            here.modules.push(relative(repo, dir)?);
        } else {
            here.modules.push(relative(repo, &fragment.path)?);
        }
    }
    if leaf {
        if root.names_packages() {
            here.packages.push(name.to_string());
        }
        return Ok(here);
    }
    let below: Fragments = subdirs
        .iter()
        .map(|subdir| fragments(repo, &subdir.path, &subdir.name, root))
        .collect::<Result<_>>()?;
    Ok([here, below].into_iter().collect())
}

/// One directory entry the walk reads: its name, and its path.
struct Entry {
    name: String,
    path: PathBuf,
}

/// A directory as the walk reads it: the `.nix` fragments it holds and the
/// subdirectories below it, each sorted by name. Placement trees and whatever
/// nix does not read are left out.
struct Entries {
    nix: Vec<Entry>,
    subdirs: Vec<Entry>,
}

impl Entries {
    /// Read `dir`. A link is a fragment exactly when it is named `.nix` —
    /// `import` resolves it — and refused by name otherwise.
    fn read(dir: &Path) -> Result<Self> {
        let mut read: Vec<_> = std::fs::read_dir(dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .collect::<std::io::Result<_>>()
            .with_context(|| format!("reading {}", dir.display()))?;
        read.sort_by_key(std::fs::DirEntry::file_name);

        let mut entries = Entries {
            nix: Vec::new(),
            subdirs: Vec::new(),
        };
        for entry in read {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let placement = TREES.contains(&name.as_str());
            let kind = entry
                .file_type()
                .with_context(|| format!("reading {}", path.display()))?;
            if kind.is_symlink() && !name.ends_with(".nix") && !placement {
                bail!(
                    "{}: `{name}` is a link — a fragment is named `.nix` and a subtree is a \
                     directory, and nix reads neither through a link",
                    dir.display()
                );
            }
            if placement {
                continue;
            }
            if name.ends_with(".nix") {
                entries.nix.push(Entry { name, path });
            } else if path.is_dir() {
                entries.subdirs.push(Entry { name, path });
            }
        }
        Ok(entries)
    }
}

/// Whether a `.nix` fragment holds nothing to import.
fn empty(path: &Path) -> Result<bool> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(text.trim().is_empty())
}

/// Every file the selection places, in walk order: a `home/` tree at `~`, a
/// `root/` tree at `/`. Which users a `~` is expanded for is the host's, so
/// the placement carries the destination the tree states and nothing else.
fn placements(repo: &Path, dir: &Path) -> Result<Vec<Placement>> {
    files_under(dir)?
        .into_iter()
        .filter_map(|path| tree_of(dir, &path).map(|(tree, sub)| (path, tree, sub)))
        .map(|(path, tree, sub)| {
            let secret = path.extension().is_some_and(|x| x == SECRET);
            let placed = sub.strip_suffix(&format!(".{SECRET}")).unwrap_or(&sub);
            Ok(Placement {
                src: relative(repo, &path)?,
                path: match tree {
                    "home" => format!("~/{placed}"),
                    // `tree_of` names one of two trees; the other is `root`.
                    _ => format!("/{placed}"),
                },
                secret,
            })
        })
        .collect()
}

/// The placement tree `path` belongs to and its path within it; `None` for
/// files outside any tree (modules, and whatever else a selection carries).
/// Components before the tree are grouping (`git/home/…`), skipped. Pure in
/// the paths, so it answers for a file that does not exist yet.
pub(crate) fn tree_of(dir: &Path, path: &Path) -> Option<(&'static str, String)> {
    let rel = path.strip_prefix(dir).ok()?;
    let mut comps = rel.components();
    let tree = comps
        .by_ref()
        .find_map(|c| TREES.iter().copied().find(|&t| c.as_os_str() == t))?;
    Some((tree, comps.as_path().to_string_lossy().into_owned()))
}

/// The selection's content hash: BLAKE3 over every file it holds, each path
/// and its bytes, in sorted order. Pure Rust and pure in the tree — authoring
/// computes it without nix, and the verifier recomputes it identically.
fn content(repo: &Path, dir: &Path) -> Result<Hash> {
    let mut hasher = blake3::Hasher::new_derive_key(SELECTION);
    for path in files_under(dir)? {
        let bytes = std::fs::read(&path).with_context(|| format!("hashing {}", path.display()))?;
        let rel = relative(repo, &path)?;
        // Each field is length-prefixed, so no pair of trees hashes alike by
        // running a path into the bytes that follow it.
        hasher.update(&(rel.len() as u64).to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update(&(bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(Hash::blake3(hasher.finalize().as_bytes()))
}

/// Every file below `dir`, sorted per directory — deterministic, so the lock
/// is stable across authorings.
fn files_under(dir: &Path) -> Result<Vec<PathBuf>> {
    WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|e| match e {
            Ok(e) if e.file_type().is_file() => Some(Ok(e.into_path())),
            Ok(_) => None,
            Err(e) => Some(Err(
                anyhow::Error::new(e).context(format!("walking {}", dir.display()))
            )),
        })
        .collect()
}

/// A path as the lock writes it: relative to the data repo, forward slashes.
fn relative(repo: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(repo)
        .with_context(|| format!("{} lies outside {}", path.display(), repo.display()))?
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

    fn walk(repo: &Path, root: Root, name: &str) -> Result<Selection> {
        selection(repo, root, &name.parse().unwrap())
    }

    /// A group imports every fragment it holds and walks every subtree below
    /// it. A leaf takes its own name — the directory is what nix imports — and
    /// under features/ that name is a package too.
    #[test]
    fn a_group_imports_its_fragments_and_a_leaf_names_itself() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/shell/tmux.nix", "{ }\n");
        write(repo.path(), "features/shell/zsh/default.nix", "{ }\n");
        write(repo.path(), "features/shell/eza.nix", "\n");
        write(repo.path(), "features/shell/zsh/home/.zshrc", "z\n");

        let shell = walk(repo.path(), Root::Features, "shell").unwrap();
        assert_eq!(
            shell.modules,
            ["features/shell/tmux.nix", "features/shell/zsh"]
        );
        // The empty fragment is the package declaration; the leaf directory is
        // a package by its own name.
        assert_eq!(shell.packages, ["eza", "zsh"]);
        assert_eq!(shell.files.len(), 1);
        assert_eq!(shell.files[0].path, "~/.zshrc");
    }

    /// A selection with no `.nix` at all is a leaf: under features/ it is the
    /// package alone.
    #[test]
    fn a_selection_of_nothing_but_a_package_holds_no_module() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/hello/home/.hello", "hi\n");
        let hello = walk(repo.path(), Root::Features, "hello").unwrap();
        assert!(hello.modules.is_empty());
        assert_eq!(hello.packages, ["hello"]);
    }

    /// The leaf convention is features/' own: a settings or users leaf names
    /// no package.
    #[test]
    fn the_package_convention_is_features_alone() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "settings/base/default.nix", "{ }\n");
        write(repo.path(), "users/dyl/default.nix", "{ }\n");
        for (root, name) in [(Root::Settings, "base"), (Root::Users, "dyl")] {
            let selected = walk(repo.path(), root, name).unwrap();
            assert!(selected.packages.is_empty(), "{root}/{name}");
            assert_eq!(selected.modules, [format!("{root}/{name}")]);
        }
    }

    /// A leaf's subdirectories are implementation: its `default.nix` imports
    /// what it wants, and the walk does not reach past it.
    #[test]
    fn a_leafs_subtree_is_its_own_business() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "settings/base/default.nix", "{ }\n");
        write(repo.path(), "settings/base/parts/extra.nix", "{ }\n");
        let base = walk(repo.path(), Root::Settings, "base").unwrap();
        assert_eq!(base.modules, ["settings/base"]);
    }

    /// Placement is by tree position: `home/` at `~`, `root/` at `/`, the
    /// sealed suffix off the destination and kept in the source.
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
        let base = walk(repo.path(), Root::Settings, "base").unwrap();
        let placed: Vec<(&str, &str, bool)> = base
            .files
            .iter()
            .map(|f| (f.src.as_str(), f.path.as_str(), f.secret))
            .collect();
        assert_eq!(
            placed,
            [
                ("settings/base/git/home/.gitconfig", "~/.gitconfig", false),
                ("settings/base/root/etc/issue", "/etc/issue", false),
                (
                    "settings/base/root/var/lib/secrets/token.secret",
                    "/var/lib/secrets/token",
                    true
                ),
            ]
        );
    }

    /// The hash is the selection's content: a byte or a path moves it, and
    /// nothing else does.
    #[test]
    fn the_hash_is_the_selections_content() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/dev/default.nix", "{ }\n");
        let first = walk(repo.path(), Root::Features, "dev").unwrap().hash;

        write(repo.path(), "features/dev/default.nix", "{ x = 1; }\n");
        let edited = walk(repo.path(), Root::Features, "dev").unwrap().hash;
        assert_ne!(first, edited);

        write(repo.path(), "features/dev/default.nix", "{ }\n");
        assert_eq!(
            walk(repo.path(), Root::Features, "dev").unwrap().hash,
            first
        );

        // A file added to the selection is part of it, wherever it sits.
        write(repo.path(), "features/dev/home/.gitconfig", "[]\n");
        assert_ne!(
            walk(repo.path(), Root::Features, "dev").unwrap().hash,
            first
        );
    }

    /// Two selections holding identical bytes under different names hash
    /// differently: the path is part of the content.
    #[test]
    fn a_selections_paths_are_part_of_its_hash() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/one/default.nix", "{ }\n");
        write(repo.path(), "features/two/default.nix", "{ }\n");
        assert_ne!(
            walk(repo.path(), Root::Features, "one").unwrap().hash,
            walk(repo.path(), Root::Features, "two").unwrap().hash
        );
    }

    #[test]
    fn an_absent_selection_names_its_root() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join("features")).unwrap();
        let err = walk(repo.path(), Root::Features, "ghost").unwrap_err();
        assert!(err.to_string().contains("features/ghost"), "{err}");
    }

    /// Nix reads neither a fragment nor a subtree through a link, so the walk
    /// refuses one by name rather than composing what nix would not.
    #[test]
    fn a_link_that_is_no_fragment_is_refused() {
        let repo = tempfile::tempdir().unwrap();
        write(repo.path(), "features/dev/default.nix", "{ }\n");
        std::os::unix::fs::symlink("default.nix", repo.path().join("features/dev/linked")).unwrap();
        let err = walk(repo.path(), Root::Features, "dev").unwrap_err();
        assert!(err.to_string().contains("is a link"), "{err}");
    }
}
