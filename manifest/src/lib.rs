//! A locket's files as types, and the declaration they state.
//!
//! The files ([`Files`]) are `locket.toml`, or each `chain/<name>.toml` of a chain ([`Locket`]),
//! the vendors' accounts under `accounts/`, and the names of the sealed files ([`SecretFile`]).
//! Each component's `component.toml` is a [`Component`]. A vendor's account file is handed to its
//! provider as it is: `manifest` knows no vendor. A host's system installs its [`Membership`] of
//! its locket, which the command reads on a machine that holds none of the files.
//!
//! The decisions are pure functions of the files and what was observed, each refusing with an
//! [`Error`]:
//!
//! - [`evaluation`]: what `deploy` evaluates: each host's configuration of the locket's flake,
//!   and each app on a builder's platform.
//! - [`secrets`]: the sealed files each host reads, each the setting of the component on it that
//!   places them, which the command seals to that host.
//! - [`declare`]: the [`Declaration`](schema::declaration::Declaration), with the components the
//!   command's own kernel runs, the machines each vendor must hold, and the [`Note`]s of the
//!   files. Roles and classes place locket's components, by each one's `runs`; `[apps.*]` place
//!   apps; the native components run on every host.
//! - [`records`]: the DNS records of the names, each by the vendor whose zone holds it.

use serde::de::DeserializeOwned;

mod component;
mod declare;
mod error;
mod files;
mod membership;
mod records;
mod secret;
mod secrets;

pub use component::{Class, Component, Place, Port, Stated};
pub use declare::{Declared, Exists, declare, evaluation, image};
pub use error::Error;
pub use files::{App, Files, Host, Locket, Part, Role};
pub use membership::Membership;
pub use records::{Addressed, Pending, records};
pub use secret::{SecretFile, SecretName, UserName};
pub use secrets::{Note, Secret, secrets};

/// Parses `text` as the file `file`.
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
    serde_path_to_error::deserialize(deserializer).map_err(|error| {
        let path = error.path().to_string();
        Error::Value {
            file: file.to_owned(),
            key: if path == "." { file.to_owned() } else { path },
            message: error.inner().message().to_owned(),
        }
    })
}

#[cfg(test)]
mod tests;
