//! Types for a locket's files, and the declaration computed from them.
//!
//! Nix reads the locket's files once. The attribute `locket` of the locket's flake ([`Printed`])
//! contains each locket's file as nix read it, and each host as its configuration evaluates. The
//! files ([`Files`]) consist of those lockets ([`Locket`]), the vendors' accounts under
//! `accounts/`, and the names of the sealed files ([`SecretFile`]). Each component's
//! `component.toml` is parsed as a [`Component`]. A vendor's account file is passed to its
//! provider unchanged, so `manifest` does not know about any vendor. A host's system installs the
//! [`HostFile`] of its locket, which the command reads on a machine that has none of the files.
//!
//! The decisions are pure functions of the files and the observed state, and each returns an
//! [`Error`] on failure:
//!
//! - [`apps`]: each app of a locket, built on the first platform of a builder.
//! - [`command`]: the components that the operator's kernel runs.
//! - [`Manifest`]: a locket's files as nix evaluated them, with the values computed from them.
//!   [`secrets`](Manifest::secrets) returns the sealed files each host reads, each as the setting
//!   of the component on that host that places them; the command seals them to that host.
//!   [`declare`](Manifest::declare) computes the
//!   [`Declaration`](schema::declaration::Declaration) once, with each host's system and each app
//!   as a store path and the derivation that builds it, the machines each vendor must provide,
//!   and the [`Note`]s of the files. [`records`](Manifest::records) returns the DNS records of
//!   the hostnames, each assigned to the vendor whose zone contains it.

use std::collections::{BTreeMap, BTreeSet};

use schema::Name;
use serde::de::DeserializeOwned;

mod component;
mod declare;
mod error;
mod evaluated;
mod files;
#[cfg(test)]
mod fixture;
mod host_file;
mod records;
mod secret;
mod secrets;

pub use component::{Class, Component, Place, Port, Stated};
pub use declare::{Declared, Keys, Source, accessed, apps, command};
pub use error::Error;
pub use evaluated::{Bucket, Evaluated, Evaluation, Flake, HostnameOption, Printed, Read, System};
pub use files::{Account, Accounted, App, At, Files, Host, Locket, Machine, Objects, Part, Role};
pub use host_file::HostFile;
pub use records::{Addressed, Pending};
pub use secret::{SecretFile, SecretName, UserName};
pub use secrets::{Note, Secret};

/// The locket `locket` of `files`, with its hosts and apps as nix evaluated them (`evaluated`)
/// and the settings of each component of locket's release (`release`). Its methods compute the
/// decisions specified by the files.
#[derive(Debug, Clone, Copy)]
pub struct Manifest<'a> {
    files: &'a Files,
    locket: &'a Locket,
    release: &'a BTreeMap<Name, Stated>,
    evaluated: &'a Evaluated,
}

impl<'a> Manifest<'a> {
    /// Creates the manifest of the locket `locket` of `files`, with its hosts and apps from
    /// `evaluated` and the settings of each component of locket's release from `release`.
    #[must_use]
    pub fn new(
        files: &'a Files,
        locket: &'a Locket,
        release: &'a BTreeMap<Name, Stated>,
        evaluated: &'a Evaluated,
    ) -> Manifest<'a> {
        Manifest {
            files,
            locket,
            release,
            evaluated,
        }
    }

    /// Returns the sealed files each host reads, each the setting of the component on it that
    /// places them, and the notes of the files.
    ///
    /// # Errors
    ///
    /// Returns an error if the files' secrets are invalid.
    pub fn secrets(&self) -> Result<(Vec<Secret>, Vec<Note>), Error> {
        secrets::secrets(self.files, self.locket, self.release, self.evaluated)
    }

    /// Returns the declaration specified by the files, with the machines and buckets each vendor
    /// must provide, and its hosts keyed by `keys`.
    ///
    /// # Errors
    ///
    /// Returns an error if the files specify something that cannot be applied.
    pub fn declare(&self, keys: &Keys) -> Result<Declared, Error> {
        declare::declare(self.files, self.locket, self.release, self.evaluated, keys)
    }

    /// Returns the DNS records of the hostnames, each pointing at each edge's addresses in
    /// `addresses`. A record for an edge in `awaited`, whose addresses are not yet observed, is
    /// pending.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unaddressed`] for a name with no edge that has a public address or is
    /// awaited, and [`Error::Unzoned`] for a record that no zone contains.
    pub fn records(
        &self,
        addresses: &BTreeMap<Name, Vec<String>>,
        awaited: &BTreeSet<Name>,
    ) -> Result<Addressed, Error> {
        records::records(
            self.files,
            self.locket,
            self.release,
            self.evaluated,
            addresses,
            awaited,
        )
    }
}

/// Parses `text` as the TOML file `file`.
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

/// Reads `value`, the file `file` as nix read it.
fn json<T: DeserializeOwned>(value: &serde_json::Value, file: &str) -> Result<T, Error> {
    serde_path_to_error::deserialize(value.clone())
        .map_err(|error| refused(file, error.path(), error.inner().to_string()))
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

    use serde_json::json;

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn invalid_toml_is_refused_at_its_line() {
        let refused = "memory = \"64 MiB\"\n[grants\nproc = []\n".parse::<Component>();
        assert_matches!(refused, Err(Error::Syntax { line: 2, .. }));
    }

    #[test]
    fn an_unknown_key_is_refused_with_its_path() {
        let mut printed = Fixture::new().printed;
        let fixture = printed.lockets.get_mut("fixture").expect("the fixture");
        fixture.stated["hosts"]["exeter"]["colour"] = json!("blue");
        let refused = Files::parse(&printed.lockets, [], []);
        assert_matches!(
            refused,
            Err(Error::Value { file, key, .. }) if file == "locket.toml" && key == "hosts.exeter.colour"
        );
    }
}
