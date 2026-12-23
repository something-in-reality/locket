//! A locket's directory as types, and the declaration computed from it.
//!
//! Nix evaluates the directory into [`Printed`]. [`Files`] adds the sealed files, and [`Definition::read`]
//! each component's world and `component.toml`. [`Manifest::declare`] computes the declaration from them,
//! or the [`Error`] in them.

use std::collections::BTreeMap;

use schema::Name;
use serde::de::DeserializeOwned;

mod component;
mod declare;
mod error;
mod evaluated;
mod files;
mod host_file;
mod keys;
mod locket;
mod running;
mod secret;
mod secrets;
#[cfg(feature = "test-utils")]
pub mod test;

pub use component::{Class, Component, Definition, Place, Runs};
pub use declare::Declared;
pub use error::{Error, Need};
pub use evaluated::{Bucket, Evaluation, Flake, Image, Input, Printed, Sealed, System};
pub use files::{Account, Files, accounts};
pub use host_file::HostFile;
pub use locket::{App, At, Host, Locket, Machine, Part};
pub use schema::UserName;
pub use secret::{SecretFile, SecretName};
pub use secrets::{Note, Secret, Source};

/// What a declaration is computed from.
#[derive(Debug, Clone, Copy)]
pub struct Manifest<'a> {
    files: &'a Files,
    release: &'a BTreeMap<Name, Definition>,
    printed: &'a Printed,
    apps: &'a BTreeMap<Name, Flake>,
}

impl<'a> Manifest<'a> {
    /// Creates the manifest of `files`, with the components of `release` and the apps that nix built.
    #[must_use]
    pub fn new(
        files: &'a Files,
        release: &'a BTreeMap<Name, Definition>,
        printed: &'a Printed,
        apps: &'a BTreeMap<Name, Flake>,
    ) -> Manifest<'a> {
        Manifest {
            files,
            release,
            printed,
            apps,
        }
    }
}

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

fn refused(file: &str, path: &serde_path_to_error::Path, message: String) -> Error {
    let path = path.to_string();
    Error::Value {
        file: file.to_owned(),
        key: if path == "." { file.to_owned() } else { path },
        message,
    }
}
