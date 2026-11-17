//! [`Input`]: everything nix and the host's process read of one host, rendered as TOML.
//! Evaluation passes it on standard input, `lib.compose` reads it with `builtins.fromTOML`, and the
//! host's NixOS module renders it back into the closure as the process's `--config`.

use std::collections::BTreeSet;
use std::str::FromStr;

use identity::Name;
use lock::placement::File;
use lock::role::{Builder, Inputs, Provisioner};
use lock::{App, Declaration, Host, User};
use nix::{FlakeRef, Platform};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// What `lib.compose` and the host's process read of one host: its name, platform and nixpkgs
/// pin, the release its state follows, its modules, packages, users and files, the apps it runs,
/// and the roles it holds with their inputs.
///
/// The input holds what this host is and nothing of the rest of the cluster. TOML has no null, so
/// an input omits what it lacks, and `lib.compose` reads each such field as `host.<field> or
/// <default>`. The generic system's input names no host and holds no role.
///
/// # Examples
///
/// The host's process, reading its input:
///
/// ```no_run
/// use build::Input;
///
/// let input: Input = fs_err::read_to_string("/nix/store/…-belmont.toml")?.parse()?;
/// let log = input.roles.log;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Input {
    /// The host's name, its `networking.hostName`; absent on the generic system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Name>,
    /// The platform the system builds for.
    pub platform: Platform,
    /// The nixpkgs the system builds from, locked.
    pub nixpkgs: FlakeRef,
    /// The NixOS release the host's state follows.
    pub state_version: String,
    /// The infra modules the host's selections name.
    pub modules: Vec<String>,
    /// The packages the host's selections name.
    pub packages: BTreeSet<String>,
    /// The users the host carries, each with its home document's key sealed to the host.
    pub users: Vec<User>,
    /// The files the host places.
    pub files: Vec<File>,
    /// The apps the host runs.
    pub apps: Vec<App>,
    /// The roles the host holds.
    #[serde(default)]
    pub roles: Roles,
}

/// The roles a host holds, each with the inputs lock resolves for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Roles {
    /// Whether the host holds the log.
    #[serde(default, skip_serializing_if = "is_false")]
    pub log: bool,
    /// Whether the host is an object host.
    #[serde(default, skip_serializing_if = "is_false")]
    pub object: bool,
    /// The provisioner's inputs, on the provisioner's host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisioner: Option<Provisioner>,
    /// The builder's inputs, on a builder's host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builder: Option<Builder>,
}

/// Returns whether `value` is false, which TOML omits.
fn is_false(value: &bool) -> bool {
    !value
}

impl Input {
    /// Returns the input of `host`, a host of `declaration`: the generic system's input on the
    /// host's platform, with the host's name, what its selections compose, its apps and its roles.
    pub(crate) fn host(declaration: &Declaration, host: &Host) -> Self {
        Input {
            name: Some(host.name().clone()),
            modules: host.modules().to_vec(),
            packages: host.packages().clone(),
            users: host.users().to_vec(),
            files: host.files().to_vec(),
            apps: host.apps().to_vec(),
            roles: host.roles().values().cloned().collect(),
            ..Input::generic(declaration, host.platform())
        }
    }

    /// Returns the generic system's input: no host, on `platform`, from `declaration`'s nixpkgs
    /// pin and release.
    pub(crate) fn generic(declaration: &Declaration, platform: Platform) -> Self {
        Input {
            name: None,
            platform,
            nixpkgs: FlakeRef::from(declaration.nixpkgs()),
            state_version: declaration.state_version().to_owned(),
            modules: Vec::new(),
            packages: BTreeSet::new(),
            users: Vec::new(),
            files: Vec::new(),
            apps: Vec::new(),
            roles: Roles::default(),
        }
    }
}

impl FromIterator<Inputs> for Roles {
    /// Returns the roles whose inputs `inputs` holds.
    fn from_iter<I: IntoIterator<Item = Inputs>>(inputs: I) -> Self {
        inputs
            .into_iter()
            .fold(Roles::default(), |roles, inputs| match inputs {
                Inputs::Log => Roles { log: true, ..roles },
                Inputs::Object => Roles {
                    object: true,
                    ..roles
                },
                Inputs::Provisioner(provisioner) => Roles {
                    provisioner: Some(*provisioner),
                    ..roles
                },
                Inputs::Builder(builder) => Roles {
                    builder: Some(builder),
                    ..roles
                },
            })
    }
}

impl FromStr for Input {
    type Err = Error;

    /// Parses the input as `lib.compose` and the host's module render it.
    ///
    /// # Errors
    ///
    /// [`Error::Input`] when the text breaks the input's grammar.
    fn from_str(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(Error::Input)
    }
}

impl std::fmt::Display for Input {
    /// Writes the input as TOML.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = toml::to_string(self).map_err(|_| std::fmt::Error)?;
        f.write_str(&text)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;

    fn here() -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "input"]
            .iter()
            .collect()
    }

    /// Holds `input` to the committed rendering `name`, and reads the rendering back to `input`;
    /// `BLESS=1` rewrites it.
    fn known(name: &str, input: &Input) {
        let path = here().join(format!("{name}.toml"));
        let rendered = input.to_string();
        if std::env::var_os("BLESS").is_some() {
            fs::create_dir_all(here()).expect("the directory");
            fs::write(&path, &rendered).expect("blessing");
        }
        let committed = fs::read_to_string(&path).expect("the committed input");
        assert_eq!(
            committed,
            rendered,
            "{} is not the input; BLESS=1 rewrites it",
            path.display()
        );
        let read: Input = committed.parse().expect("the input reads back");
        assert_eq!(&read, input);
    }

    // Each host of lock's fixture cluster renders its committed input, and so does the generic
    // system; each reads back as itself.
    #[test]
    fn input_is_the_known_answer() {
        let cluster =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../lock/tests/fixture/clusters/dev");
        let declaration = Declaration::open(cluster).expect("the fixture");
        for host in declaration.hosts() {
            known(host.name().as_str(), &Input::host(&declaration, host));
        }
        known(
            "generic",
            &Input::generic(&declaration, Platform::Aarch64Linux),
        );
    }

    // An input refuses a field its grammar does not name.
    #[test]
    fn input_refuses_an_unknown_field() {
        let server = fs::read_to_string(here().join("local-server.toml")).expect("the input");
        assert!(server.parse::<Input>().is_ok());
        for edited in [
            format!("topology = {{}}\n{server}"),
            server.replacen("[roles]\n", "[roles]\nrepositories = []\n", 1),
        ] {
            assert_ne!(edited, server);
            let refusal = edited.parse::<Input>().expect_err(&edited);
            assert!(matches!(refusal, Error::Input(_)), "{refusal}");
        }
    }
}
