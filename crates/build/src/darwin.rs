//! A darwin host in the chain: the [`Configuration`] `lib.compose` reads of it, and [`System`], what
//! its derivation builds. A darwin system is activated on its Mac by nix-darwin, and no record
//! names one.

use std::collections::BTreeSet;
use std::fmt;

use identity::Name;
use lock::file::File;
use lock::{Declaration, UserName, darwin};
use nix::{FlakeRef, Output, StorePath};
use serde::Serialize;

/// What `lib.compose` reads of one darwin host: its name, platform, nixpkgs pin and nix-darwin
/// pin, and its modules, packages, users and files. `Display` writes it as TOML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Configuration {
    /// The host's name, its `networking.hostName`.
    name: Name,
    /// The platform the system builds for.
    platform: darwin::Platform,
    /// The nixpkgs the system builds from, locked.
    nixpkgs: FlakeRef,
    /// The nix-darwin that evaluates the system, locked.
    nix_darwin: FlakeRef,
    /// The infra modules the host's imports hold.
    modules: Vec<String>,
    /// The packages the host's imports name.
    packages: BTreeSet<String>,
    /// The users whose files the host carries.
    users: Vec<UserName>,
    /// The files the host manages.
    files: Vec<File>,
}

impl Configuration {
    /// Returns the configuration of `host`, a darwin host of `declaration`.
    pub(crate) fn new(declaration: &Declaration, host: &darwin::Host) -> Self {
        Configuration {
            name: host.name().clone(),
            platform: host.platform(),
            nixpkgs: FlakeRef::from(declaration.nixpkgs()),
            nix_darwin: FlakeRef::from(host.nix_darwin()),
            modules: host.modules().to_vec(),
            packages: host.packages().clone(),
            users: host.users().to_vec(),
            files: host.files().to_vec(),
        }
    }
}

impl fmt::Display for Configuration {
    /// Writes the configuration as TOML.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = toml::to_string(self).map_err(|_| fmt::Error)?;
        f.write_str(&text)
    }
}

/// A darwin system: the store path of its toplevel, `config.system.build.toplevel`, which
/// nix-darwin's `darwin-rebuild switch` sets as the system profile and activates.
///
/// [`Derivation::build`](nix::Derivation::build) returns one. `Display` writes the store path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct System(StorePath);

impl System {
    /// Returns the toplevel's store path.
    #[must_use]
    pub fn store_path(&self) -> &StorePath {
        &self.0
    }
}

impl Output for System {
    type Error = nix::Error;

    /// Returns the system whose toplevel nix built at `out_path`.
    fn from_out_path(out_path: StorePath) -> nix::Result<Self> {
        Ok(System(out_path))
    }
}

impl fmt::Display for System {
    /// Writes the toplevel's store path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    // The darwin host of lock's fixture cluster renders its committed configuration: its files
    // below `/Users`, its nix-darwin pin, and neither a role, a secret nor a state version.
    // `BLESS=1` rewrites it.
    #[tokio::test]
    async fn configuration_is_the_known_answer() {
        let declaration = crate::cluster::tests::fixture_declaration().await;
        let [host] = declaration.darwin_hosts().collect::<Vec<_>>()[..] else {
            panic!("expected one darwin host");
        };
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/configuration/laptop.toml");
        let rendered = Configuration::new(&declaration, host).to_string();
        if std::env::var_os("BLESS").is_some() {
            fs::write(&path, &rendered).expect("blessing");
        }
        let committed = fs::read_to_string(&path).expect("the committed configuration");
        assert_eq!(
            committed,
            rendered,
            "{} is not the configuration; BLESS=1 rewrites it",
            path.display()
        );
        let read: toml::Table = committed.parse().expect("the configuration reads back");
        for absent in ["roles", "state-version"] {
            assert!(!read.contains_key(absent), "{absent}");
        }
        assert!(!committed.contains("secret"), "{committed}");
    }
}
