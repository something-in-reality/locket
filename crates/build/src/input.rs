//! [`Input`]: everything nix and the host's process read of one host, rendered as TOML.
//! Evaluation passes it on standard input, `lib.compose` reads it with `builtins.fromTOML`, and the
//! host's NixOS module renders it back into the closure as the process's `--config`.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use identity::{EndpointId, Name};
use lock::placement::File;
use lock::role::{Builder, Inputs, Role, Topology};
use lock::{Declaration, Host, UserName};
use log::{Access, Payload as _};
use nix::{FlakeRef, Platform};
use protocol::{Deploy, Status};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// What `lib.compose` and the host's process read of one host: its name, platform and nixpkgs
/// pin, the release its state follows, its modules, packages, users and files, the cluster's
/// topology, and the inputs of the roles it holds: the builder's on the builder's host, and the
/// log's access table on the log's host.
///
/// TOML has no null, so an input omits what it lacks: the generic system's input its name and the
/// topology, and every host's the inputs of the roles it lacks. `lib.compose` reads each as
/// `host.<field> or null`.
///
/// # Examples
///
/// The host's process, reading its input:
///
/// ```no_run
/// use build::Input;
///
/// let input: Input = fs_err::read_to_string("/nix/store/…-belmont.toml")?.parse()?;
/// let roles = input.topology.map(|topology| topology.roles).unwrap_or_default();
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Input {
    /// The host's name, its `networking.hostName`; absent on the generic system.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<Name>,
    /// The platform the system builds for.
    pub platform: Platform,
    /// The nixpkgs the system builds from.
    pub nixpkgs: FlakeRef,
    /// The NixOS release the host's state follows.
    pub state_version: String,
    /// The infra modules the host's selections name.
    pub modules: Vec<String>,
    /// The packages the host's selections name.
    pub packages: BTreeSet<String>,
    /// The users the host carries.
    pub users: Vec<UserName>,
    /// The files the host places.
    pub files: Vec<File>,
    /// Which hosts hold each role, and the cluster's members; absent on the generic system.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topology: Option<Topology>,
    /// The builder's inputs, on the builder's host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub builder: Option<Builder>,
    /// The log's access table, on the log's host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<Access>,
}

impl Input {
    /// Returns the input of `host`, a host of `declaration`.
    pub(crate) fn host(declaration: &Declaration, host: &Host) -> Self {
        let builder = match host.roles().get(&Role::Builder) {
            Some(Inputs::Builder(builder)) => Some(builder.as_ref().clone()),
            _ => None,
        };
        Input {
            name: Some(host.name().clone()),
            platform: host.platform(),
            nixpkgs: FlakeRef::from(declaration.nixpkgs()),
            state_version: declaration.state_version().to_owned(),
            modules: host.modules().to_vec(),
            packages: host.packages().clone(),
            users: host.users().to_vec(),
            files: host.files().to_vec(),
            topology: Some(declaration.topology()),
            builder,
            access: host
                .roles()
                .contains_key(&Role::Log)
                .then(|| access(declaration)),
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
            topology: None,
            builder: None,
            access: None,
        }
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

/// Returns the log's access table for `declaration`: `deploy`, written by the builder's host, and
/// `status`, written by every host.
fn access(declaration: &Declaration) -> Access {
    let builders = declaration
        .topology()
        .roles
        .get(&Role::Builder)
        .into_iter()
        .flatten()
        .map(|id| EndpointId::from(*id))
        .collect();
    let hosts = declaration
        .hosts()
        .map(|host| EndpointId::from(host.id()))
        .collect();
    Access(BTreeMap::from([
        (Deploy::TOPIC.to_owned(), builders),
        (Status::TOPIC.to_owned(), hosts),
    ]))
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
}
