//! A locket's directory as types, and the declaration computed from it.
//!
//! Nix evaluates the directory into [`Printed`], and [`Files`] adds the sealed files. [`Manifest::declare`] computes
//! the declaration from them, or the [`Error`] in them.

use seal::Seal;
use serde::de::DeserializeOwned;

mod declare;
mod error;
mod evaluated;
mod files;
mod host_file;
mod keys;
mod locket;
mod resources;
mod running;
mod secret;
mod secrets;

pub use declare::Declared;
pub use error::Error;
pub use evaluated::{Component, Evaluation, Image, Printed, Versions};
pub use files::Files;
pub use host_file::HostFile;
pub use locket::{Bucket, Host, Locket, Machine, Storage};
pub use schema::UserName;
pub use secret::SecretFile;

/// What a declaration is computed from.
#[derive(Debug, Clone, Copy)]
pub struct Manifest<'a> {
    files: &'a Files,
    printed: &'a Printed,
    seal: Seal,
}

impl<'a> Manifest<'a> {
    /// Creates the manifest of `files`, which nix evaluated as `printed`. Its declaration has the credentials of
    /// machines as `seal` seals them.
    #[must_use]
    pub fn new(files: &'a Files, printed: &'a Printed, seal: Seal) -> Manifest<'a> {
        Manifest {
            files,
            printed,
            seal,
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
