//! What `lib.compose` writes of declaration's fixture hosts, and `lib.locket` of
//! `tests/locket/`, committed under `tests/composed/` by the flake's `configuration` check, reads
//! back as the types that read it from a system and a locket.

use std::path::PathBuf;

use build::{Requirements, SystemConfiguration};
use protocol::process::Process;

/// The composed files of the fixture host `host`.
fn composed(host: &str, file: &str) -> String {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "composed", host, file]
        .iter()
        .collect();
    fs_err::read_to_string(path).expect("the committed file")
}

// A guest's and a Mac's requirements, system configuration and process each parse. The guest's
// services read sealed, derived and signing-key secrets, its user reads two, and it states a name
// and records; the Mac requires nothing of the accounts.
#[test]
fn composed_files_parse() {
    for host in ["dev-3", "laptop"] {
        let requirements: Requirements =
            serde_json::from_str(&composed(host, "requirements.json")).expect("requirements");
        let _: SystemConfiguration =
            serde_json::from_str(&composed(host, "configuration.json")).expect("a configuration");
        let process: Process = toml::from_str(&composed(host, "process.toml")).expect("a process");
        assert_eq!(requirements.secrets.opened, process.secrets, "`{host}`");
    }
    let guest: Requirements =
        serde_json::from_str(&composed("dev-3", "requirements.json")).expect("requirements");
    assert_eq!(guest.secrets.opened.services.len(), 4);
    let users = &guest.secrets.opened.users;
    assert_eq!(
        users.values().map(|user| user.len()).collect::<Vec<_>>(),
        [2]
    );
    assert_eq!(guest.accounts.names.len(), 1);
    assert_eq!(guest.accounts.dns.values().map(Vec::len).sum::<usize>(), 2);
    let mac: Requirements =
        serde_json::from_str(&composed("laptop", "requirements.json")).expect("requirements");
    assert_eq!(mac.accounts, declaration::Requirements::default());
}

// The records the locket's own module states read as `deploy` reads them, with their proxying.
#[test]
fn the_lockets_records_parse() {
    let records: declaration::dns::Records =
        serde_json::from_str(&composed("locket", "records.json")).expect("records");
    let stated: Vec<_> = records.values().flatten().collect();
    assert_eq!(stated.len(), 1);
    assert_eq!(stated[0].proxied, Some(true));
}
