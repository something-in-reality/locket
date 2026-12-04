//! What the tests build a locket's requirements and its accounts from: a known key, account files
//! from TOML, and a [`Required`] host by host.

use std::collections::BTreeMap;

use identity::{Name, Root, Seed};
use provider::{Locket, Required, Requirements, Table};

use crate::files::Files;

/// The tests' key: the known-answer seed `00 01 .. 1f`.
pub(crate) fn root() -> Seed<Root> {
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("root.seed");
    let hex: String = (0u8..32).map(|byte| format!("{byte:02x}")).collect();
    std::fs::write(&path, hex).expect("the seed's file");
    Seed::read(&path).expect("the seed")
}

/// Returns `text` as a name.
pub(crate) fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// Returns the account files `files`, each `(<provider>, <account>, <toml>)`.
pub(crate) fn files(files: &[(&str, &str, &str)]) -> Files {
    Files::from_iter(files.iter().map(|(provider, account, text)| {
        let table: toml::Table = text.parse().expect("an account's file");
        ((*provider).to_owned(), (*account).to_owned(), table)
    }))
}

/// Returns `kind`'s table `value`, as `machine` or `bucket` holds it.
pub(crate) fn table(kind: &str, value: &str) -> Table {
    Table {
        kind: kind.to_owned(),
        value: value.parse().expect("a table"),
    }
}

/// Returns `json` as requirements, as a host's `configuration.json` holds them.
pub(crate) fn requirements(json: serde_json::Value) -> Requirements {
    serde_json::from_value(json).expect("requirements")
}

/// Returns what the locket `name` of `root` requires: nothing yet, its bucket `bucket` held by
/// its store hosts `store`.
pub(crate) fn required(
    root: &Seed<Root>,
    name: &str,
    bucket: Option<Table>,
    store: &[&str],
) -> Required {
    let name = self::name(name);
    Required {
        locket: Locket {
            id: root.child(&name).id(),
            name,
            bucket,
            store: store.iter().map(|host| self::name(host)).collect(),
        },
        requirements: Requirements::default(),
        hosts: BTreeMap::new(),
    }
}

/// Adds the host `name` of `system`, made as `machine` where given, requiring `requirements`.
pub(crate) fn host(
    root: &Seed<Root>,
    required: &mut Required,
    name: &str,
    system: &str,
    machine: Option<Table>,
    requirements: Requirements,
) {
    let host = self::name(name);
    let id = root.child(&required.locket.name).child(&host).id();
    required.hosts.insert(
        host.clone(),
        provider::Host {
            name: host,
            id,
            system: system.parse().expect("a platform"),
            machine,
            requirements,
        },
    );
}
