//! [`Configuration`]: everything nix and the host's process read of one host, rendered as TOML.
//! Evaluation passes it on standard input, `lib.compose` reads it with `builtins.fromTOML`, and the
//! host's NixOS module writes its `process` table into the closure as the process's `--config`.

use std::collections::BTreeSet;
use std::str::FromStr;

use identity::Name;
use lock::{Declaration, Host};
use nix::{FlakeRef, Platform};
use protocol::process::{Content, File, Process};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// What `lib.compose` reads of one host: its name, platform and nixpkgs pin, the release its
/// state follows, its modules and packages, the platforms it emulates, the files it links to
/// their store copies, and [`Process`], what the host's process reads.
///
/// The configuration holds what this host is and nothing of the rest of the cluster. The base
/// system's configuration names no host, which TOML omits, and holds no role.
///
/// # Examples
///
/// Reading a host's configuration back from its rendering:
///
/// ```no_run
/// use build::Configuration;
///
/// let configuration: Configuration = fs_err::read_to_string("host.toml")?.parse()?;
/// let roles = configuration.process.roles;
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
    /// The platforms the host builds for under emulation.
    pub emulated_systems: BTreeSet<Platform>,
    /// The managed files that link to their store copies.
    pub files: Vec<File>,
    /// What the host's process reads: its users, the managed files that hold a secret, and its
    /// roles.
    pub process: Process,
}

impl Configuration {
    /// Returns the configuration of `host`, a host of `declaration`: the base system's
    /// configuration on the host's platform, with the host's name, what its imports compose and
    /// its roles.
    pub(crate) fn host(declaration: &Declaration, host: &Host) -> Self {
        let (secrets, files) = host
            .files()
            .iter()
            .cloned()
            .partition(|file| matches!(file.content, Content::Secret(_)));
        Configuration {
            name: Some(host.name().clone()),
            modules: host.modules().to_vec(),
            packages: host.packages().clone(),
            emulated_systems: host.emulated_systems().clone(),
            files,
            process: Process {
                users: host.users().to_vec(),
                files: secrets,
                roles: declaration.topology().roles().held(host.name()).collect(),
            },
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
            emulated_systems: BTreeSet::new(),
            files: Vec::new(),
            process: Process::default(),
        }
    }
}

impl FromStr for Configuration {
    type Err = Error;

    /// Parses the configuration as `lib.compose` reads it.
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
            server.replacen("[process]\n", "[process]\nmodules = []\n", 1),
        ] {
            assert_ne!(edited, server);
            let refusal = edited.parse::<Configuration>().expect_err(&edited);
            assert!(matches!(refusal, Error::Configuration(_)), "{refusal}");
        }
    }
}
