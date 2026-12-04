//! [`Configuration`]: what `lib.compose` reads of one host, rendered as TOML; and
//! [`LocketConfiguration`], what `lib.locket` reads of the locket.

use declaration::{File, Host, Locket, Membership, Readable, RekeyedSecret, StateVersion};
use identity::{Name, UserName};
use nix::Platform;
use provider::Table;
use serde::Serialize;

/// What `lib.compose` reads of one host, the read-only options under `locket`: its name, its
/// platform, the UDP port its endpoint binds, its state version, the parts it takes, its users,
/// the files it links to their store copies, every secret it may read, its locket's membership,
/// the locket's roles, and where a driver makes it its `machine` table.
///
/// The base system's configuration names no host or membership, which TOML omits, holds no host
/// in a role, and takes no part.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Configuration {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Name>,
    system: Platform,
    port: u16,
    state_version: StateVersion,
    modules: Vec<String>,
    users: Vec<UserName>,
    files: Vec<File>,
    readable: Readable<RekeyedSecret>,
    #[serde(skip_serializing_if = "Option::is_none")]
    membership: Option<Membership>,
    roles: Roles,
    #[serde(skip_serializing_if = "Option::is_none")]
    machine: Option<Table>,
}

/// The locket's roles as `[roles]` states them, the same on every host: `store`, the store hosts'
/// names, the first holding the log.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
struct Roles {
    store: Vec<Name>,
}

impl Configuration {
    /// Returns the configuration of `host`, a host of `locket`, of `state_version`.
    pub(crate) fn host(locket: &Locket, host: &Host, state_version: StateVersion) -> Self {
        Configuration {
            name: Some(host.name().clone()),
            system: host.system(),
            port: net::PORT,
            state_version,
            modules: host.modules().to_vec(),
            users: host.users().to_vec(),
            files: host.files().to_vec(),
            readable: host.secrets().clone(),
            membership: Some(locket.membership()),
            roles: Roles {
                store: locket.store().to_vec(),
            },
            machine: host.machine().cloned(),
        }
    }

    /// Returns the configuration of the base system on `system` of `state_version`.
    pub(crate) fn base(system: Platform, state_version: StateVersion) -> Self {
        Configuration {
            name: None,
            system,
            port: net::PORT,
            state_version,
            modules: Vec::new(),
            users: Vec::new(),
            files: Vec::new(),
            readable: Readable::default(),
            membership: None,
            roles: Roles::default(),
            machine: None,
        }
    }
}

/// What `lib.locket` reads of the locket: the parts of `[locket] modules`, declaration-relative.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct LocketConfiguration<'a> {
    modules: &'a [String],
}

impl<'a> LocketConfiguration<'a> {
    /// Returns the configuration of `locket`.
    pub(crate) fn new(locket: &'a Locket) -> Self {
        LocketConfiguration {
            modules: locket.modules(),
        }
    }
}

/// Returns `configuration` as TOML.
pub(crate) fn render(configuration: &impl Serialize) -> String {
    toml::to_string(configuration).expect("a configuration serializes as TOML")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::flake::tests::fixture_declaration;

    /// The committed renderings of declaration's fixture locket, which the Nix checks compose.
    pub(crate) fn renderings() -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "configuration"]
            .iter()
            .collect()
    }

    /// Holds `configuration` to the committed rendering `name`; `BLESS=1` rewrites it.
    fn known(dir: &Path, name: &str, configuration: &impl Serialize) {
        let path = dir.join(format!("{name}.toml"));
        let rendered = render(configuration);
        if std::env::var_os("BLESS").is_some() {
            fs::create_dir_all(dir).expect("the directory");
            fs::write(&path, &rendered).expect("blessing");
        }
        let committed = fs::read_to_string(&path).expect("the committed configuration");
        assert_eq!(
            committed,
            rendered,
            "{} is not the configuration; BLESS=1 rewrites it",
            path.display()
        );
    }

    // Each host of declaration's fixture, of both classes, renders its committed configuration,
    // which reads back with the locket's membership; and so do the base system and the locket's
    // own.
    #[test]
    fn configuration_is_the_known_answer() {
        let locket = fixture_declaration();
        for host in locket.hosts() {
            let state_version = host.state_version().cloned().expect("a state version");
            let configuration = Configuration::host(&locket, host, state_version);
            known(&renderings(), host.name().as_str(), &configuration);
            let rendered: toml::Table = render(&configuration).parse().expect("a document");
            let membership = rendered["membership"].clone().try_into::<Membership>();
            assert_eq!(membership.expect("a membership"), locket.membership());
        }
        let release = StateVersion::Release("26.11".to_owned());
        let base = Configuration::base(Platform::Aarch64Linux, release);
        known(&renderings(), "base", &base);
        known(&renderings(), "locket", &LocketConfiguration::new(&locket));
    }
}
