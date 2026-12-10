//! A locket's files as types, and the declaration they state.
//!
//! Nix reads the locket's files once: the attribute `locket` of the locket's flake ([`Printed`])
//! holds each locket's file as nix read it, and each host as its configuration evaluates. The
//! files ([`Files`]) are those lockets ([`Locket`]), the vendors' accounts under `accounts/`, and
//! the names of the sealed files ([`SecretFile`]). Each component's `component.toml` is a
//! [`Component`]. A vendor's account file is handed to its provider as it is: `manifest` knows no
//! vendor. A host's system installs its [`HostFile`] of its locket, which the command reads on
//! a machine that holds none of the files.
//!
//! The decisions are pure functions of the files and what was observed, each refusing with an
//! [`Error`]:
//!
//! - [`apps`]: each app of a locket, built on the first platform of a builder.
//! - [`secrets`]: the sealed files each host reads, each the setting of the component on it that
//!   places them, which the command seals to that host.
//! - [`command`]: the components the command's own kernel runs.
//! - [`declare`]: the [`Declaration`](schema::declaration::Declaration), stated once: each host's
//!   system and each app as a store path and the derivation that makes it, the machines each
//!   vendor must hold, and the [`Note`]s of the files. Roles and classes place locket's
//!   components, by each one's `runs`; `[apps.*]` place apps; the native components run on every
//!   host.
//! - [`records`]: the DNS records of the hostnames, each by the vendor whose zone holds it.

use serde::de::DeserializeOwned;

mod component;
mod declare;
mod error;
mod evaluated;
mod files;
mod host_file;
mod records;
mod secret;
mod secrets;

pub use component::{Class, Component, Place, Port, Stated};
pub use declare::{Declared, Keys, Source, accessed, apps, command, declare, image};
pub use error::Error;
pub use evaluated::{Bucket, Evaluated, Evaluation, Flake, Hostname, Printed, Read, System};
pub use files::{App, Files, Host, Locket, Objects, Part, Role};
pub use host_file::HostFile;
pub use records::{Addressed, Pending, records};
pub use secret::{SecretFile, SecretName, UserName};
pub use secrets::{Note, Secret, secrets};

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

/// Returns the refusal of the key at `path` of the file `file`, for `message`.
fn refused(file: &str, path: &serde_path_to_error::Path, message: String) -> Error {
    let path = path.to_string();
    Error::Value {
        file: file.to_owned(),
        key: if path == "." { file.to_owned() } else { path },
        message,
    }
}

#[cfg(test)]
mod tests;
