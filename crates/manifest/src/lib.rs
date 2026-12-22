//! A locket's directory as types, and the declaration computed from it.
//!
//! Nix evaluates the directory once, into [`Printed`]: each [`Locket`], whose shape locket's
//! options have checked, and each host and app as they evaluate. [`Files`] adds the sealed
//! files, and [`Definition::read`] each component's world and
//! `component.toml`; [`Manifest`] computes from them, as pure functions that return an [`Error`]
//! for what spans files or the world:
//!
//! - [`apps`]: the platform each app is built on.
//! - [`command`]: the components the operator's kernel runs.
//! - [`Manifest::secrets`]: the sealed files each host reads.
//! - [`Manifest::declare`]: the declaration, with the machines and buckets each vendor provides.
//! - [`Manifest::records`]: the DNS records of the hostnames, each by the vendor of its zone.
//! - [`Locket::continues`]: whether a deploy keeps the database's one history from the
//!   declaration the hosts run.

use std::collections::BTreeMap;

use schema::Name;
use serde::de::DeserializeOwned;

mod component;
mod connect;
#[cfg(test)]
mod connections;
mod declare;
mod error;
mod evaluated;
mod files;
#[cfg(test)]
mod fixture;
mod host_file;
mod locket;
mod records;
mod running;
mod secret;
mod secrets;
#[cfg(feature = "test-utils")]
pub mod test;

pub use component::{Class, Component, Definition, Place, Runs};
pub use connect::{Connect, Import, Missing, Unconnectable};
pub use declare::{Declared, apps, command, copier};
pub use error::{Error, Need};
pub use evaluated::{Bucket, Evaluation, Flake, Input, Printed, Record, Sealed, System};
pub use files::{Account, Files, accounts};
pub use host_file::HostFile;
pub use locket::{App, BucketOptions, Guest, Host, Locket, Part, Provided, Role, Vendored};
pub use records::{Addressed, Pending};
pub use schema::UserName;
pub use secret::{SecretFile, SecretName};
pub use secrets::{Note, Secret, Source};

/// The locket `locket` of `files`, with its hosts as nix printed them (`printed`), its apps as nix
/// built them (`apps`), and the definition of each component of locket's release (`release`).
/// Its methods compute the decisions specified by the files.
#[derive(Debug, Clone, Copy)]
pub struct Manifest<'a> {
    files: &'a Files,
    locket: &'a Locket,
    release: &'a BTreeMap<Name, Definition>,
    printed: &'a Printed,
    apps: &'a BTreeMap<Name, Flake>,
}

impl<'a> Manifest<'a> {
    /// Creates the manifest of the locket `locket` of `files`, with its hosts from `printed`, its
    /// apps from `apps`, and the definition of each component of locket's release from `release`.
    #[must_use]
    pub fn new(
        files: &'a Files,
        locket: &'a Locket,
        release: &'a BTreeMap<Name, Definition>,
        printed: &'a Printed,
        apps: &'a BTreeMap<Name, Flake>,
    ) -> Manifest<'a> {
        Manifest {
            files,
            locket,
            release,
            printed,
            apps,
        }
    }
}

/// Parses `text` as the TOML file `file`: a component's `component.toml`, or a host file.
fn parse<T: DeserializeOwned>(text: &str, file: &str) -> Result<T, Error> {
    let deserializer = toml::Deserializer::parse(text).map_err(|error| {
        let start = error.span().map_or(0, |span| span.start);
        Error::Syntax {
            file: file.to_owned(),
            line: text
                .bytes()
                .take(start)
                .filter(|&byte| byte == b'\n')
                .count()
                + 1,
            message: error.message().to_owned(),
        }
    })?;
    serde_path_to_error::deserialize(deserializer)
        .map_err(|error| refused(file, error.path(), error.inner().message().to_owned()))
}

/// Returns the error for the key at `path` in the file `file`, with `message`.
fn refused(file: &str, path: &serde_path_to_error::Path, message: String) -> Error {
    let path = path.to_string();
    Error::Value {
        file: file.to_owned(),
        key: if path == "." { file.to_owned() } else { path },
        message,
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use crate::*;

    #[test]
    fn invalid_toml_is_refused_at_its_line() {
        let refused =
            "memory = \"64 MiB\"\n[connect\n\"kernel/host\" = [\"*\"]\n".parse::<Component>();
        assert_matches!(refused, Err(Error::Syntax { line: 2, .. }));
    }
}
