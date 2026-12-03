//! The declaration's directory as nix's store models it, and the walk over it.
//!
//! Each directory a host imports becomes the modules nix imports and the files it manages: a
//! module, `modules/<module>/`, is a folder of parts, each `<part>.nix` or `<part>/default.nix`
//! beside the part's `home/`, `secrets/` and other files, and a user's folder, `users/<user>/`,
//! is one part. The walk runs once, in Rust; nix reads its result as given.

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

/// The tree of a part's managed files, `<part>/home/`, landing below each carrying user's home.
///
/// A part's store copy, `lib.compose`'s, leaves it out.
pub(crate) const HOME: &str = "home";

/// The `.nix` file a part's directory holds, which `import <dir>` resolves the part through.
const DEFAULT_NIX: &str = "default.nix";

/// The extension of a part that is one file.
const NIX: &str = ".nix";

/// A module's shape, as a refusal of another names it.
const MODULE: &str = "a module holds parts alone, each `<part>.nix`, or `<part>/default.nix` \
     beside the part's `home/`, `secrets/` and other files";

/// A part's directory's shape, as a refusal of another names it.
const PART: &str = "a part's directory, as a user's folder, holds `default.nix` beside its \
     `home/`, `secrets/` and other files";

/// One directory a host imports: a module or a user, named, which must exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Import<'a> {
    /// `modules/<name>`: a module the host lists, a folder of parts.
    Module(&'a ModuleName),
    /// `users/<name>`: a user the host carries, one part.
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

    /// Returns the refusal of the import where its directory is absent, naming the directory to
    /// create.
    fn unknown(&self) -> Error {
        let (kind, name, holds) = match self {
            Import::Module(name) => ("module", name.as_str(), "a folder of parts"),
            Import::User(user) => ("user", user.as_str(), "one part"),
        };
        Error::declared_with_help(
            format!("unknown {kind} `{name}`"),
            format!("create `{}/`, {holds}", self.path().display()),
        )
    }

    /// Returns the users, of the host's `users`, that carry the directory's `home/` files: a
    /// user's own directory its user, a module every user.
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

/// Every directory a locket's hosts import, walked once, by path.
#[derive(Debug, Default)]
pub(crate) struct Imports(BTreeMap<PathBuf, Contents>);

impl Imports {
    /// Walks and keeps each of `imports` within the directory `declaration` not yet walked.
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
                Some(FileSystemObject::Directory(entries)) => contents(import, &path, entries)?,
                _ => return Err(import.unknown()),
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
    /// Panics if the walk covered no such import.
    fn index(&self, import: Import<'_>) -> &Contents {
        &self.0[&import.path()]
    }
}

/// What one import holds, walked: the modules nix imports and the files it manages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Contents {
    /// Its parts, declaration-relative, in name order: a `.nix` file, or a directory nix imports
    /// through its `default.nix`.
    pub(crate) modules: Vec<String>,
    /// The files its parts' `home/` trees manage, in walk order.
    pub(crate) files: Vec<ManagedFile>,
}

/// One managed file: its source in the declaration, and its path below the home of
/// each user that carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManagedFile {
    /// The file's declaration-relative path.
    pub(crate) source: String,
    /// Its path below a home.
    pub(crate) path: String,
}

/// Returns what `import`, the directory `dir` holding `entries`, holds: a user's folder is one
/// part, and each entry of a module's folder is one, a `<part>.nix` file or a `<part>/`
/// directory.
///
/// # Errors
///
/// [`Error::Declared`] if a module's folder holds other than parts, among them a `default.nix`,
/// `home/` or `secrets/` of its own, or a part does not walk ([`part`]).
fn contents(
    import: Import<'_>,
    dir: &Path,
    entries: &BTreeMap<OsString, FileSystemObject>,
) -> Result<Contents> {
    let mut contents = Contents::default();
    if let Import::User(_) = import {
        part(dir, entries, &mut contents)?;
        return Ok(contents);
    }
    for (name, entry) in entries {
        let path = dir.join(name);
        let name = name.to_string_lossy();
        let reserved = [DEFAULT_NIX, HOME, secret::SECRETS].contains(&name.as_ref());
        match entry {
            FileSystemObject::Regular { .. } if name.ends_with(NIX) && !reserved => {
                contents.modules.push(relative(&path));
            }
            FileSystemObject::Directory(entries) if !reserved => {
                part(&path, entries, &mut contents)?;
            }
            FileSystemObject::Symlink { .. } => return Err(link(&path)),
            FileSystemObject::Regular { .. } | FileSystemObject::Directory(_) => {
                return Err(Error::declared(format!(
                    "unsupported `{}`: {MODULE}",
                    path.display()
                )));
            }
        }
    }
    Ok(contents)
}

/// Adds the part at `dir`, holding `entries`, to `contents`: the directory, which nix imports
/// through its `default.nix`, and each file of its `home/` tree, at its path below the tree.
///
/// # Errors
///
/// [`Error::Declared`] if `dir` holds no `default.nix`, holds a link at any depth, or its
/// `home/` tree holds a sealed file: a secret is the part's own `secrets/<name>.secret`, which a
/// user reads by name.
fn part(
    dir: &Path,
    entries: &BTreeMap<OsString, FileSystemObject>,
    contents: &mut Contents,
) -> Result<()> {
    if !matches!(
        entries.get(OsStr::new(DEFAULT_NIX)),
        Some(FileSystemObject::Regular { .. })
    ) {
        return Err(Error::declared(format!(
            "missing `{}`: {PART}",
            dir.join(DEFAULT_NIX).display()
        )));
    }
    let mut files = Vec::new();
    for (name, entry) in entries {
        walk(entry, &dir.join(name), &mut files)?;
    }
    contents.modules.push(relative(dir));
    let home = dir.join(HOME);
    for path in &files {
        let Ok(below) = path.strip_prefix(&home) else {
            continue;
        };
        let source = relative(path);
        let below = relative(below);
        if secret::sealed_stem(&path.file_name().unwrap_or_default().to_string_lossy()).is_some() {
            let placed = below.strip_suffix(secret::SUFFIX).unwrap_or(&below);
            let part = relative(dir);
            return Err(Error::declared(format!(
                "unsupported `{source}`: a `{HOME}/` tree holds plain files alone; seal the \
                 secret as `{part}/{secrets}/<name>.secret` and set \
                 `locket.secrets.<name>.path = \"{placed}\"`",
                secrets = secret::SECRETS,
            )));
        }
        contents.files.push(ManagedFile {
            source,
            path: below,
        });
    }
    Ok(())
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

/// Appends the path of every regular file of `object`, at `path`, to `files`, sorted per
/// directory.
///
/// A link is refused, as nix reads `.nix` files and managed files as regular files.
fn walk(object: &FileSystemObject, path: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    match object {
        FileSystemObject::Directory(entries) => {
            for (name, entry) in entries {
                walk(entry, &path.join(name), files)?;
            }
        }
        FileSystemObject::Regular { .. } => files.push(path.to_owned()),
        FileSystemObject::Symlink { .. } => return Err(link(path)),
    }
    Ok(())
}

/// Returns the refusal of the link at `path`.
fn link(path: &Path) -> Error {
    Error::declared(format!("unsupported symbolic link `{}`", path.display()))
}

/// Returns a declaration-relative path as the input writes it.
fn relative(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Returns the declaration at `path` as nix's store models it, less what its ignore files
/// exclude.
///
/// `.gitignore` and `.ignore` files apply with git's semantics at every depth. Hidden files are
/// kept; every `.git` is left out.
///
/// # Errors
///
/// - [`Error::Ignore`] if the walk or an ignore file fails.
/// - [`Error::Io`] if a file or a link cannot be read.
/// - [`Error::Declared`] if the directory holds other than regular files, links and directories.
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

/// Returns what a directory entry is, for an error that names it.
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
    use expect_test::expect;

    use super::*;
    use crate::error::render;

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

    // A module is a folder of parts, in name order: each `.nix` file, and each directory, which
    // nix imports through its `default.nix` and whose other files are its data; a part's `home/`
    // tree is managed. A user's folder is one part.
    #[test]
    fn module_holds_parts_and_a_user_is_one() {
        let declaration = tempfile::tempdir().expect("a directory");
        for (path, body) in [
            ("modules/shell/tmux.nix", "{ }\n"),
            ("modules/shell/zsh/default.nix", "{ }\n"),
            ("modules/shell/zsh/home/.zshrc", "z\n"),
            ("modules/shell/typst/default.nix", "{ }\n"),
            ("modules/shell/typst/tinymist.nix", "{ }\n"),
            ("modules/shell/firefox/default.nix", "{ }\n"),
            ("modules/shell/firefox/theme/manifest.json", "{}\n"),
            ("modules/shell/firefox/theme/home/kept", "data\n"),
            ("users/dyl/default.nix", "{ }\n"),
            ("users/dyl/home/.config/token", "x"),
        ] {
            write(declaration.path(), path, body);
        }
        let shell = module("shell");
        let dyl: UserName = "dyl".parse().expect("a user name");
        let imports = [Import::Module(&shell), Import::User(&dyl)];
        let walked = walked(declaration.path(), &imports).expect("the walk");
        let contents = &walked[Import::Module(&shell)];
        assert_eq!(
            contents.modules,
            [
                "modules/shell/firefox",
                "modules/shell/tmux.nix",
                "modules/shell/typst",
                "modules/shell/zsh",
            ]
        );
        assert_eq!(contents.files.len(), 1);
        assert_eq!(contents.files[0].path, ".zshrc");
        let user = &walked[Import::User(&dyl)];
        assert_eq!(user.modules, ["users/dyl"]);
        assert_eq!(user.files[0].source, "users/dyl/home/.config/token");
        assert_eq!(user.files[0].path, ".config/token");
    }

    // A module's folder holds parts alone: a `default.nix`, `home/` or `secrets/` of its own, or
    // any other file, is refused, naming its path and the shape; so is a part's directory or a
    // user's folder without its `default.nix`.
    #[test]
    fn module_or_part_of_another_shape_is_refused() {
        let mut rendered = String::new();
        for path in [
            "modules/mail/default.nix",
            "modules/mail/home/.config/x",
            "modules/mail/secrets/key.secret",
            "modules/mail/notes.md",
        ] {
            let declaration = tempfile::tempdir().expect("a directory");
            write(declaration.path(), "modules/mail/stalwart.nix", "{ }\n");
            write(declaration.path(), path, "x\n");
            let mail = module("mail");
            let refusal = walked(declaration.path(), &[Import::Module(&mail)]).expect_err(path);
            rendered.push_str(&format!("{}\n", render(&refusal)));
        }
        let declaration = tempfile::tempdir().expect("a directory");
        write(declaration.path(), "modules/mail/stalwart/home/.x", "x\n");
        write(declaration.path(), "users/sam/home/.x", "x\n");
        let mail = module("mail");
        let refusal = walked(declaration.path(), &[Import::Module(&mail)]).expect_err("a part");
        rendered.push_str(&format!("{}\n", render(&refusal)));
        let sam: UserName = "sam".parse().expect("a user name");
        let refusal = walked(declaration.path(), &[Import::User(&sam)]).expect_err("a user");
        rendered.push_str(&format!("{}\n", render(&refusal)));
        expect![[r#"
            unsupported `modules/mail/default.nix`: a module holds parts alone, each `<part>.nix`, or `<part>/default.nix` beside the part's `home/`, `secrets/` and other files
            unsupported `modules/mail/home`: a module holds parts alone, each `<part>.nix`, or `<part>/default.nix` beside the part's `home/`, `secrets/` and other files
            unsupported `modules/mail/secrets`: a module holds parts alone, each `<part>.nix`, or `<part>/default.nix` beside the part's `home/`, `secrets/` and other files
            unsupported `modules/mail/notes.md`: a module holds parts alone, each `<part>.nix`, or `<part>/default.nix` beside the part's `home/`, `secrets/` and other files
            missing `modules/mail/stalwart/default.nix`: a part's directory, as a user's folder, holds `default.nix` beside its `home/`, `secrets/` and other files
            missing `users/sam/default.nix`: a part's directory, as a user's folder, holds `default.nix` beside its `home/`, `secrets/` and other files
        "#]].assert_eq(&rendered);
    }

    // A module and a user must exist, and each names its directory when absent.
    #[test]
    fn absent_module_or_user_is_refused() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let ghost = module("ghost");
        let refusal = walked(infrastructure.path(), &[Import::Module(&ghost)]).expect_err("absent");
        let mut rendered = format!("{}\n", render(&refusal));
        let user: UserName = "sam".parse().expect("a user's name");
        let refusal = walked(infrastructure.path(), &[Import::User(&user)]).expect_err("absent");
        rendered.push_str(&format!("{}\n", render(&refusal)));
        expect![[r#"
            unknown module `ghost`
              help: create `modules/ghost/`, a folder of parts
            unknown user `sam`
              help: create `users/sam/`, one part
        "#]]
        .assert_eq(&rendered);
    }

    // A module's name is one directory of modules/.
    #[test]
    fn module_name_is_one_directory() {
        for text in ["apps/alt", "", "Apps", "a_b"] {
            let refusal = ModuleName::try_from(text.to_owned()).expect_err(text);
            assert!(matches!(refusal, Error::Value { .. }), "{text}: {refusal}");
        }
    }

    // A file lands at its position in its part's `home/` tree; a file named `.secret` alone is
    // plain, and a sealed file is refused, naming where the part's secret goes.
    #[test]
    fn path_is_the_home_trees_position() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        let base = module("base");
        write(
            infrastructure.path(),
            "modules/base/git/default.nix",
            "{ }\n",
        );
        write(
            infrastructure.path(),
            "modules/base/git/home/.gitconfig",
            "[]\n",
        );
        write(
            infrastructure.path(),
            "modules/base/git/home/.secret",
            "plain\n",
        );
        let walk = walked(infrastructure.path(), &[Import::Module(&base)]).expect("the walk");
        let managed: Vec<_> = walk[Import::Module(&base)]
            .files
            .iter()
            .map(|file| (file.source.as_str(), file.path.as_str()))
            .collect();
        assert_eq!(
            managed,
            [
                ("modules/base/git/home/.gitconfig", ".gitconfig"),
                ("modules/base/git/home/.secret", ".secret"),
            ]
        );
        write(
            infrastructure.path(),
            "modules/base/git/home/.config/token.secret",
            "sealed\n",
        );
        let refusal = walked(infrastructure.path(), &[Import::Module(&base)]).expect_err("sealed");
        expect![[r#"unsupported `modules/base/git/home/.config/token.secret`: a `home/` tree holds plain files alone; seal the secret as `modules/base/git/secrets/<name>.secret` and set `locket.secrets.<name>.path = ".config/token"`"#]].assert_eq(&render(&refusal));
    }

    #[test]
    fn link_anywhere_in_an_import_is_refused() {
        let infrastructure = tempfile::tempdir().expect("a directory");
        write(
            infrastructure.path(),
            "modules/dev/tools/default.nix",
            "{ }\n",
        );
        let at = infrastructure.path().join("modules/dev/tools/linked");
        std::os::unix::fs::symlink("/dev/null", &at).expect("a link");
        let dev = module("dev");
        let refusal = walked(infrastructure.path(), &[Import::Module(&dev)]).expect_err("a link");
        expect!["unsupported symbolic link `modules/dev/tools/linked`"]
            .assert_eq(&render(&refusal));
    }
}
