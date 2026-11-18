//! [`Configuration`]: everything nix and the host's process read of one host, rendered as TOML.
//! Evaluation passes it on standard input, `lib.compose` reads it with `builtins.fromTOML`, and the
//! host's NixOS module renders it back into the closure as the process's `--config`.

use std::collections::BTreeSet;
use std::str::FromStr;

use identity::Name;
use lock::file::File;
use lock::role::Roles;
use lock::{Declaration, Host, UserName};
use nix::{FlakeRef, Platform};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// What `lib.compose` and the host's process read of one host: its name, platform and nixpkgs
/// pin, the release its state follows, its modules, packages, users and files, and the roles it
/// holds.
///
/// The configuration holds what this host is and nothing of the rest of the cluster. TOML has no
/// null, so a configuration omits what it lacks, and `lib.compose` reads each such field as
/// `host.<field> or <default>`. The base system's configuration names no host and holds no role.
///
/// # Examples
///
/// Reading a host's configuration back from its rendering:
///
/// ```no_run
/// use build::Configuration;
///
/// let configuration: Configuration = fs_err::read_to_string("host.toml")?.parse()?;
/// let log = configuration.roles.log;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Configuration {
    /// The host's name, its `networking.hostName`; absent on the base system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Name>,
    /// The platform the system builds for.
    pub platform: Platform,
    /// The nixpkgs the system builds from, locked.
    pub nixpkgs: FlakeRef,
    /// The NixOS release the host's state follows.
    pub state_version: String,
    /// The infra modules the host's imports hold.
    pub modules: Vec<String>,
    /// The packages the host's imports name.
    pub packages: BTreeSet<String>,
    /// The users the host carries.
    pub users: Vec<UserName>,
    /// The files the host manages.
    pub files: Vec<File>,
    /// The roles the host holds.
    #[serde(default)]
    pub roles: Roles,
}

impl Configuration {
    /// Returns the configuration of `host`, a host of `declaration`: the base system's
    /// configuration on the host's platform, with the host's name, what its imports compose and
    /// its roles.
    pub(crate) fn host(declaration: &Declaration, host: &Host) -> Self {
        Configuration {
            name: Some(host.name().clone()),
            modules: host.modules().to_vec(),
            packages: host.packages().clone(),
            users: host.users().to_vec(),
            files: host.files().to_vec(),
            roles: host.roles().clone(),
            ..Configuration::base(declaration, host.platform())
        }
    }

    /// Returns the base system's configuration: no host, on `platform`, from `declaration`'s
    /// nixpkgs pin and release.
    pub(crate) fn base(declaration: &Declaration, platform: Platform) -> Self {
        Configuration {
            name: None,
            platform,
            nixpkgs: FlakeRef::from(declaration.nixpkgs()),
            state_version: declaration.state_version().to_owned(),
            modules: Vec::new(),
            packages: BTreeSet::new(),
            users: Vec::new(),
            files: Vec::new(),
            roles: Roles::default(),
        }
    }
}

impl FromStr for Configuration {
    type Err = Error;

    /// Parses the configuration as `lib.compose` and the host's module render it.
    ///
    /// # Errors
    ///
    /// [`Error::Configuration`] when the text breaks the configuration's grammar.
    fn from_str(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(Error::Configuration)
    }
}

impl std::fmt::Display for Configuration {
    /// Writes the configuration as TOML.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = toml::to_string(self).map_err(|_| std::fmt::Error)?;
        f.write_str(&text)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    fn here() -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "configuration"]
            .iter()
            .collect()
    }

    /// Holds `configuration` to the committed rendering `name`, and reads the rendering back to
    /// `configuration`; `BLESS=1` rewrites it.
    fn known(name: &str, configuration: &Configuration) {
        let path = here().join(format!("{name}.toml"));
        let rendered = configuration.to_string();
        if std::env::var_os("BLESS").is_some() {
            fs::create_dir_all(here()).expect("the directory");
            fs::write(&path, &rendered).expect("blessing");
        }
        let committed = fs::read_to_string(&path).expect("the committed configuration");
        assert_eq!(
            committed,
            rendered,
            "{} is not the configuration; BLESS=1 rewrites it",
            path.display()
        );
        let read: Configuration = committed.parse().expect("the configuration reads back");
        assert_eq!(&read, configuration);
    }

    // Each host of lock's fixture cluster renders its committed configuration, and so does the
    // base system; each reads back as itself.
    #[tokio::test]
    async fn configuration_is_the_known_answer() {
        let declaration = crate::cluster::tests::fixture_declaration().await;
        for host in declaration.hosts() {
            known(
                host.name().as_str(),
                &Configuration::host(&declaration, host),
            );
        }
        known(
            "base",
            &Configuration::base(&declaration, Platform::Aarch64Linux),
        );
    }

    // A configuration refuses a field its grammar does not name.
    #[test]
    fn configuration_refuses_an_unknown_field() {
        let server =
            fs::read_to_string(here().join("local-server.toml")).expect("the configuration");
        assert!(server.parse::<Configuration>().is_ok());
        for edited in [
            format!("topology = {{}}\n{server}"),
            server.replacen("[roles]\n", "[roles]\nrepositories = []\n", 1),
        ] {
            assert_ne!(edited, server);
            let refusal = edited.parse::<Configuration>().expect_err(&edited);
            assert!(matches!(refusal, Error::Configuration(_)), "{refusal}");
        }
    }
}
