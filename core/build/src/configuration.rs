//! [`Configuration`]: what `lib.compose` reads of one host, rendered as TOML.

use declaration::{File, Host, Locket, Membership, Readable, RekeyedSecret, StateVersion};
use identity::{Name, UserName};
use nix::Platform;
use provider::Table;
use serde::Serialize;

/// What `lib.compose` reads of one host, the read-only options under `locket`: its name, its
/// platform, the UDP port its endpoint binds, its state version, the parts it takes, its users,
/// the files it links to their store copies, every secret it may read, its locket's membership,
/// the locket's store hosts, and where a driver makes it its `machine` table.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Configuration {
    name: Name,
    system: Platform,
    port: u16,
    state_version: StateVersion,
    modules: Vec<String>,
    users: Vec<UserName>,
    files: Vec<File>,
    readable: Readable<RekeyedSecret>,
    membership: Membership,
    store: Vec<Name>,
    #[serde(skip_serializing_if = "Option::is_none")]
    machine: Option<Table>,
}

impl Configuration {
    /// Returns the configuration of `host`, a host of `locket`, of `state_version`.
    pub(crate) fn host(locket: &Locket, host: &Host, state_version: StateVersion) -> Self {
        Configuration {
            name: host.name().clone(),
            system: host.system(),
            port: net::PORT,
            state_version,
            modules: host.modules().to_vec(),
            users: host.users().to_vec(),
            files: host.files().to_vec(),
            readable: host.secrets().clone(),
            membership: locket.membership(),
            store: locket.store().to_vec(),
            machine: host.machine().cloned(),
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
    // which reads back with the locket's membership.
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
    }
}
