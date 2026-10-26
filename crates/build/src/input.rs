//! [`Input`]: everything nix reads of one host, rendered as TOML. Evaluation passes it on
//! standard input, and `lib.compose` reads it with `builtins.fromTOML`.

use std::collections::{BTreeMap, BTreeSet};

use identity::{EndpointId, Name};
use lock::placement::File;
use lock::role::{Role, Service};
use lock::{Declaration, Host, UserName};
use log::{Access, Payload as _, Topic};
use nix::{FlakeRef, Platform};
use protocol::{Deploy, Status};
use serde::Serialize;

/// The generic system's packages: it composes no host's selections.
static PACKAGES: BTreeSet<String> = BTreeSet::new();

/// The generic system's roles: it holds none.
static ROLES: BTreeMap<Role, Service> = BTreeMap::new();

/// What `lib.compose` reads of one host: its name, platform and nixpkgs pin, the release its state
/// follows, its modules, packages, users and files, the service it runs for each role, and on the
/// log role's host, the log's access table.
///
/// TOML has no null, so an input omits what it lacks: the generic system's input its name, and
/// every other host's input the log's access table. `lib.compose` reads each as
/// `host.<field> or null`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Input<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a Name>,
    platform: Platform,
    nixpkgs: FlakeRef,
    state_version: &'a str,
    modules: &'a [String],
    packages: &'a BTreeSet<String>,
    users: &'a [UserName],
    files: &'a [File],
    roles: &'a BTreeMap<Role, Service>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log: Option<Access>,
}

impl<'a> Input<'a> {
    /// Returns the input of `host`, a host of `declaration`.
    pub(crate) fn host(declaration: &'a Declaration, host: &'a Host) -> Self {
        Input {
            name: Some(host.name()),
            platform: host.platform(),
            nixpkgs: FlakeRef::from(declaration.nixpkgs()),
            state_version: declaration.state_version(),
            modules: host.modules(),
            packages: host.packages(),
            users: host.users(),
            files: host.files(),
            roles: host.roles(),
            log: host
                .roles()
                .contains_key(&Role::Log)
                .then(|| access(declaration)),
        }
    }

    /// Returns the generic system's input: no host, on `platform`, from `declaration`'s nixpkgs
    /// pin and release.
    pub(crate) fn generic(declaration: &'a Declaration, platform: Platform) -> Self {
        Input {
            name: None,
            platform,
            nixpkgs: FlakeRef::from(declaration.nixpkgs()),
            state_version: declaration.state_version(),
            modules: &[],
            packages: &PACKAGES,
            users: &[],
            files: &[],
            roles: &ROLES,
            log: None,
        }
    }

    /// Returns the input as TOML.
    pub(crate) fn to_toml(&self) -> String {
        toml::to_string(self).expect("the host input renders as TOML")
    }
}

/// Returns the log's access table for `declaration`: every host's and every service's id as a
/// member, the cluster's endpoint, and two topics: `deploy`, written by the builder's services, and
/// `status`, written by every host.
fn access(declaration: &Declaration) -> Access {
    let topology = declaration.topology();
    let builders = topology
        .services
        .get(&Role::Builder)
        .into_iter()
        .flatten()
        .map(|id| EndpointId::from(*id))
        .collect();
    let hosts = declaration
        .hosts()
        .map(|host| EndpointId::from(host.id()))
        .collect();
    Access {
        members: topology.members,
        cluster: declaration.id().into(),
        topics: BTreeMap::from([
            (Deploy::TOPIC.to_owned(), Topic { writers: builders }),
            (Status::TOPIC.to_owned(), Topic { writers: hosts }),
        ]),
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

    /// Holds `input` to the committed rendering `name`; `BLESS=1` rewrites it.
    fn known(name: &str, input: &Input<'_>) {
        let path = here().join(format!("{name}.toml"));
        let rendered = input.to_toml();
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
        let read: toml::Table = rendered.parse().expect("the input reads back as TOML");
        assert!(read.contains_key("platform"));
    }

    // Each host of lock's fixture cluster renders its committed input, and so does the generic
    // system.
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
