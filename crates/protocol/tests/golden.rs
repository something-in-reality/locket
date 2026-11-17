//! The records are known answers: each one's bytes are the version, then postcard's encoding of
//! its fields, framed by hand below.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Format, Name};
use log::Offset;
use nix::{StorePath, System};
use object::Closure;
use protocol::{App, Declaration, Deploy, Provision, Roles, Status, Topology};

/// The toplevel of lock's fixture host `dev-3`, as this cycle's evaluation gave it.
const SYSTEM: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11pre-git";

/// The published directory of a declaration.
const SOURCE: &str = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-source";

/// The id of host `server`.
const SERVER: &str = "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98";

/// The operator's first endpoint id under the known-answer root.
const OPERATOR: &str = "d252a4666ac7d8850a67a5c03e803fc0686e0feafdc3456fbc6633c39f117ee7";

/// Returns `text` as postcard writes a string: its length, then its bytes.
fn string(text: &str) -> String {
    format!("{:02x}{}", text.len(), hex::encode(text))
}

fn system() -> System {
    System::from(SYSTEM.parse::<StorePath>().expect("a store path"))
}

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// Holds `record` to `known`, both ways.
fn known<T: Format + PartialEq + std::fmt::Debug>(record: &T, known: &str) {
    assert_eq!(hex::encode(record.encode()), known);
    let bytes = hex::decode(known).expect("the vector is hex");
    assert_eq!(&T::decode(&bytes).expect("the vector decodes"), record);
}

// The version, the source, the closure's 32 bytes, the belmont pin, then the topology: one host
// and its id; the log, the provisioner as `Some`, one object host and one builder; one app with
// one host and its domain as `Some`; one operator endpoint.
#[test]
fn declaration_is_the_known_answer() {
    let server = name("server");
    let roles = Roles {
        log: server.clone(),
        provisioner: Some(server.clone()),
        object: BTreeSet::from([server.clone()]),
        builder: vec![server.clone()],
    };
    let app = App {
        hosts: BTreeSet::from([server.clone()]),
        domain: Some("status.example.dev".into()),
    };
    let topology = Topology::new(
        BTreeMap::from([(server, SERVER.parse().expect("an id"))]),
        roles,
        BTreeMap::from([(name("status"), app)]),
        BTreeSet::from([OPERATOR.parse().expect("an endpoint id")]),
    )
    .expect("a topology");
    let declaration = Declaration {
        source: SOURCE.parse().expect("a store path"),
        closure: Closure::from(iroh_blobs::Hash::from_bytes([0x0e; 32])),
        belmont: String::from("github:012-dev/belmont/0123abc").into(),
        topology,
    };
    let server = string("server");
    known(
        &declaration,
        &format!(
            "00\
             {source}\
             {closure}\
             {belmont}\
             01{server}{SERVER}\
             {server}01{server}01{server}01{server}\
             01{status}01{server}01{domain}\
             01{OPERATOR}",
            source = string(SOURCE),
            closure = "0e".repeat(32),
            belmont = string("github:012-dev/belmont/0123abc"),
            status = string("status"),
            domain = string("status.example.dev"),
        ),
    );
}

// The version, the host's id, the declaration's offset, then the result: `Ok` and the system and
// the closure's 32 bytes, or `Err` and its reason.
#[test]
fn deploy_is_the_known_answer() {
    let host = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb";
    let built = Deploy {
        host: host.parse().expect("an id"),
        declaration: Offset::from(300),
        result: Ok((
            system(),
            Closure::from(iroh_blobs::Hash::from_bytes([0x0c; 32])),
        )),
    };
    known(
        &built,
        &format!("00{host}ac0200{}{}", string(SYSTEM), "0c".repeat(32)),
    );
    let failed = Deploy {
        result: Err("build failed".into()),
        ..built
    };
    known(
        &failed,
        &format!("00{host}ac0201{}", string("build failed")),
    );
}

// The version, the system, then the result as `Ok` or as `Err` and its reason.
#[test]
fn status_is_the_known_answer() {
    let switched = Status {
        system: system(),
        result: Ok(()),
    };
    known(&switched, &format!("00{}00", string(SYSTEM)));
    let failed = Status {
        system: system(),
        result: Err("activation failed".into()),
    };
    known(
        &failed,
        &format!("00{}01{}", string(SYSTEM), string("activation failed")),
    );
}

// The version, the declaration's offset, then the result as `Ok` or as `Err` and its reason.
#[test]
fn provision_is_the_known_answer() {
    let provisioned = Provision {
        declaration: Offset::from(9),
        result: Ok(()),
    };
    known(&provisioned, "000900");
    let failed = Provision {
        declaration: Offset::from(9),
        result: Err("zone not found".into()),
    };
    known(&failed, &format!("000901{}", string("zone not found")));
}
