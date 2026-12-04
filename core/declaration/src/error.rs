//! The crate's [`Error`].

use std::path::{Path, PathBuf};

use identity::{Id, Locket, Name};

use crate::host::Class;
use crate::{secret, tree};

/// The result of a `declaration` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error reading a locket's files.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The walk of the directory failed, or an ignore file failed to parse.
    #[error(transparent)]
    Ignore(#[from] ignore::Error),
    /// A document breaks TOML or its grammar.
    #[error("failed to parse `{}`", path.display())]
    Toml {
        /// The document.
        path: PathBuf,
        /// Where the grammar was left.
        source: toml::de::Error,
    },
    /// The text is not a value of the kind expected.
    #[error("invalid `{found}`: expected {expected}")]
    Value {
        /// What the grammar spells at this position.
        expected: &'static str,
        /// The text offered.
        found: String,
    },
    /// A locket's file names no locket: a path other than `locket.toml` or
    /// `chain/<name>.toml`.
    #[error("unexpected locket file `{}`", path.display())]
    LocketPath {
        /// The file.
        path: PathBuf,
    },
    /// A locket's file is not UTF-8.
    #[error("invalid locket file `{}`", path.display())]
    Text {
        /// The file.
        path: PathBuf,
        /// Where the bytes break UTF-8.
        source: std::str::Utf8Error,
    },
    /// A `locket.toml` states no `name`.
    #[error("missing `name` in `[locket]` of `{}`", path.display())]
    Unnamed {
        /// The file.
        path: PathBuf,
    },
    /// The stem of a chain's locket file is no locket's name.
    #[error("invalid locket name of `{}`", path.display())]
    Name {
        /// The file.
        path: PathBuf,
        /// What the name's grammar refused.
        source: identity::Error,
    },
    /// A chain's locket file states a name other than its stem.
    #[error("mismatched name `{stated}` in `{}`", path.display())]
    Mismatched {
        /// The file.
        path: PathBuf,
        /// The name it states.
        stated: Name,
    },
    /// A locket's file names it `chain`.
    #[error("reserved name `chain` of `{}`", path.display())]
    Reserved {
        /// The file.
        path: PathBuf,
    },
    /// `[roles] store` names no host.
    #[error("missing host of role `store`")]
    NoStore,
    /// `[roles] store` names a host twice.
    #[error("duplicate host `{host}` in role `store`")]
    StoreTwice {
        /// The host.
        host: Name,
    },
    /// `[roles] store` names a host the file does not declare.
    #[error("unknown host `{host}` in role `store`")]
    UnknownStore {
        /// The host.
        host: Name,
    },
    /// A Mac is declared and `[locket]` states no `nix-darwin`.
    #[error("missing `nix-darwin` in `[locket]` for Mac `{host}`")]
    NoDarwin {
        /// The Mac.
        host: Name,
    },
    /// `[locket] state-version` states a version of a class the locket has no host of.
    #[error("unused `{class}` in `[locket] state-version`")]
    UnusedVersion {
        /// The class.
        class: Class,
    },
    /// `[locket] modules` names a module twice.
    #[error("duplicate `{module}` in `[locket] modules`")]
    ModuleTwice {
        /// The module.
        module: String,
    },
    /// A host's `modules` or `users` names one twice.
    #[error("duplicate `{name}` in `{key}` of host `{host}`")]
    ImportTwice {
        /// The host.
        host: Name,
        /// `modules` or `users`.
        key: &'static str,
        /// The module or user.
        name: String,
    },
    /// A host imports a module or a user whose folder is absent.
    #[error("unknown {kind} `{name}`")]
    UnknownImport {
        /// `module` or `user`.
        kind: &'static str,
        /// The module or user.
        name: String,
        /// The folder, below the locket's directory.
        folder: PathBuf,
    },
    /// A module's folder holds other than parts.
    #[error("unsupported `{}`", path.display())]
    ModuleEntry {
        /// The entry, below the locket's directory.
        path: PathBuf,
    },
    /// A part's directory or a user's folder holds no `default.nix`.
    #[error("missing `{}`", path.display())]
    NoDefault {
        /// The `default.nix` absent, below the locket's directory.
        path: PathBuf,
    },
    /// A directory a host imports holds a symbolic link.
    #[error("unsupported symbolic link `{}`", path.display())]
    Link {
        /// The link.
        path: PathBuf,
    },
    /// The locket's directory holds a file other than a regular file, a link or a directory.
    #[error("unsupported {kind} `{}`", path.display())]
    FileType {
        /// The file's type, as `named pipe`.
        kind: &'static str,
        /// The file.
        path: PathBuf,
    },
    /// A part's `home/` tree holds a sealed file.
    #[error("unsupported sealed file `{path}` in a `home/` tree")]
    SealedHome {
        /// The file, below the locket's directory.
        path: String,
        /// The part, below the locket's directory.
        part: String,
        /// Where the file is placed, below the home.
        placed: String,
    },
    /// A sealed file names no secret.
    #[error("unsupported sealed file `{}`", path.display())]
    NotSecret {
        /// The file, below the locket's directory.
        path: PathBuf,
    },
    /// A secret's file is absent.
    #[error("secret `{secret}` not found")]
    NoSecret {
        /// The secret's path, below the locket's directory.
        secret: String,
    },
    /// The key does not open a sealed file: it was sealed under another key.
    #[error("failed to open secret `{secret}` with {}", key_at(.key.as_deref()))]
    Unopened {
        /// The secret's path, below the locket's directory.
        secret: String,
        /// The key's file, `None` for a key given otherwise.
        key: Option<PathBuf>,
    },
    /// Two parts of one module or one user hold an own secret of one name.
    #[error("duplicate secret `{name}` of `{}`: `{first}` and `{second}`", folder.display())]
    SecretTwice {
        /// The secret's name.
        name: String,
        /// The module's or user's folder.
        folder: PathBuf,
        /// One file.
        first: String,
        /// The other.
        second: String,
    },
    /// Two modules a host lists hold an own secret of one name.
    #[error("duplicate secret `{name}` on host `{host}`: `{first}` and `{second}`")]
    HostSecretTwice {
        /// The secret's name.
        name: String,
        /// The host.
        host: Name,
        /// One file.
        first: String,
        /// The other.
        second: String,
    },
    /// Two sources place one file in a user's home on a host.
    #[error("duplicate source for `{path}` on host `{host}`: `{first}` and `{second}`")]
    SourceTwice {
        /// The file, as `~<user>/<path>`.
        path: String,
        /// The host.
        host: Name,
        /// One source.
        first: String,
        /// The other.
        second: String,
    },
    /// A host's imports break the tree's relations.
    #[error("host `{host}`")]
    Host {
        /// The host.
        host: Name,
        /// What its imports break.
        source: Box<Error>,
    },
    /// The locket declares no host of this name.
    #[error("unknown host `{host}` in locket `{locket}`")]
    UnknownHost {
        /// The locket.
        locket: Name,
        /// The host asked for.
        host: Name,
    },
    /// A sealed file fails to decode.
    #[error("failed to read sealed file `{}`", path.display())]
    Sealed {
        /// The file.
        path: PathBuf,
        /// What the decoding refused.
        source: identity::Error,
    },
    /// The key derives another locket id than the membership names: the locket was made under
    /// another key.
    #[error("mismatched key: it derives locket id {derived}, not {pinned}")]
    Root {
        /// The locket id the membership names.
        pinned: Id<Locket>,
        /// The locket id the key derives.
        derived: Id<Locket>,
    },
    /// A key or a seal failed in `identity`.
    #[error(transparent)]
    Identity(#[from] identity::Error),
}

impl Error {
    /// Returns an [`Error::Value`] for `found`.
    pub(crate) fn value(expected: &'static str, found: impl Into<String>) -> Self {
        Error::Value {
            expected,
            found: found.into(),
        }
    }

    /// Returns what the error's reader can do, which follows it as its own `help:` line.
    #[must_use]
    pub fn help(&self) -> Option<String> {
        let help = match self {
            Error::Host { source, .. } => return source.help(),
            Error::Root { .. } => "set `LOCKET_KEY` to the key the locket was made with",
            Error::LocketPath { .. } => "a locket's file is `locket.toml` or `chain/<NAME>.toml`",
            Error::Mismatched { .. } => "a locket of `chain/` is named by its file",
            Error::UnusedVersion { class } => {
                return Some(format!("the locket has no {class} host"));
            }
            Error::UnknownImport { kind, folder, .. } => {
                let holds = if *kind == "user" {
                    "one part"
                } else {
                    "a folder of parts"
                };
                return Some(format!("create `{}/`, {holds}", folder.display()));
            }
            Error::ModuleEntry { .. } => tree::MODULE,
            Error::NoDefault { .. } => tree::PART,
            Error::SealedHome { part, placed, .. } => {
                return Some(format!(
                    "seal the secret as `{part}/{}/<name>.secret` and set \
                     `locket.secrets.<name>.path = \"{placed}\"`",
                    secret::SECRETS
                ));
            }
            Error::NotSecret { .. } => return Some(format!("a secret is {}", secret::GRAMMAR)),
            Error::NoSecret { secret } => {
                return Some(format!("seal it with `locket seal {secret}`"));
            }
            Error::Unopened { .. } => "set `LOCKET_KEY` to the key it was sealed under",
            _ => return None,
        };
        Some(help.to_owned())
    }
}

/// Returns the key at `path` as a refusal names it.
fn key_at(path: Option<&Path>) -> String {
    match path {
        Some(path) => format!("the key at `{}`", path.display()),
        None => String::from("this key"),
    }
}

/// Returns `error` as the terminal shows it: its chain joined, then its help on a line of its own.
#[cfg(test)]
pub(crate) fn render(error: &Error) -> String {
    let chain: Vec<String> =
        std::iter::successors(Some(error as &dyn std::error::Error), |e| e.source())
            .map(ToString::to_string)
            .collect();
    match error.help() {
        Some(help) => format!("{}\n  help: {help}", chain.join(": ")),
        None => chain.join(": "),
    }
}
