//! Each record's `Display`: one line, the error of a failed result escaped onto it.

use std::collections::{BTreeMap, BTreeSet};

use identity::Name;
use log::Offset;
use nix::{Derivation, StorePath, System};
use object::Closure;
use protocol::{Build, Declaration, Deploy, Roles, Status, Topology};

const SYSTEM: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11pre-git";
const DRV: &str = "/nix/store/0lr3b4cs3qb5mq3xd3gk7mhvffkf8p7a-nixos-system-dev-3-26.11pre-git.drv";
const DEV_3: &str = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb";
const SERVER: &str = "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98";

fn system() -> System {
    System::from(SYSTEM.parse::<StorePath>().expect("a store path"))
}

fn closure(byte: u8) -> Closure {
    Closure::from(iroh_blobs::Hash::from_bytes([byte; 32]))
}

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

#[test]
fn declaration_names_each_hosts_system_and_builder() {
    let roles = Roles {
        log: name("server"),
        object: BTreeSet::from([name("server")]),
        builder: vec![name("server")],
    };
    let topology = Topology::new(
        BTreeMap::from([
            (name("server"), SERVER.parse().expect("an id")),
            (name("dev-3"), DEV_3.parse().expect("an id")),
        ]),
        roles,
        BTreeSet::new(),
    )
    .expect("a topology");
    let build = |builder: Option<&str>| Build {
        derivation: Derivation::new(
            DRV.parse().expect("a store path"),
            SYSTEM.parse().expect("a store path"),
        ),
        closure: closure(0x0e),
        builder: builder.map(name),
    };
    let declaration = Declaration {
        topology,
        builds: BTreeMap::from([
            (name("server"), build(None)),
            (name("dev-3"), build(Some("server"))),
        ]),
    };
    assert_eq!(
        declaration.to_string(),
        format!("hosts dev-3: {SYSTEM} by server, server: {SYSTEM} by none")
    );
}

#[test]
fn deploy_names_its_host_declaration_and_system_or_error() {
    let built = Deploy {
        host: DEV_3.parse().expect("an id"),
        declaration: Offset::from(300),
        result: Ok((system(), closure(0x0c))),
    };
    assert_eq!(
        built.to_string(),
        format!(
            "{DEV_3} from declaration 300: {SYSTEM} as {}",
            "0c".repeat(32)
        )
    );
    let failed = Deploy {
        result: Err("error: builder failed\n  exit 1".into()),
        ..built
    };
    assert_eq!(
        failed.to_string(),
        format!("{DEV_3} from declaration 300 failed: error: builder failed\\n  exit 1")
    );
}

#[test]
fn status_names_its_system_or_failed_switch() {
    let switched = Status {
        system: system(),
        result: Ok(()),
    };
    assert_eq!(switched.to_string(), format!("running {SYSTEM}"));
    let failed = Status {
        system: system(),
        result: Err("activation failed\n".into()),
    };
    assert_eq!(
        failed.to_string(),
        format!("failed to switch to {SYSTEM}: activation failed\\n")
    );
}
