//! The records are known answers: each one's bytes are the version, then postcard's encoding of
//! its fields, framed by hand below.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Format, Host, Id, Name};
use log::Offset;
use nix::{StorePath, System};
use protocol::status::v1;
use protocol::{
    Build, Closure, Declaration, Deploy, Diagnostic, Priority, Roles, Status, Topology, Version,
};

/// The toplevel of lock's fixture host `dev-3`, as this cycle's evaluation gave it.
const SYSTEM: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11pre-git";

/// The derivation of [`SYSTEM`].
const DRV: &str = "/nix/store/0lr3b4cs3qb5mq3xd3gk7mhvffkf8p7a-nixos-system-dev-3-26.11pre-git.drv";

/// The id of host `server`.
const SERVER: &str = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";

/// The id of a host no topology here names.
const GHOST: &str = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716";

fn id(text: &str) -> Id<Host> {
    text.parse().expect("an id")
}

/// Returns `text` as postcard writes a string: its length, then its bytes.
fn string(text: &str) -> String {
    format!("{:02x}{}", text.len(), hex::encode(text))
}

fn system() -> System {
    nix::test_utils::system(SYSTEM.parse::<StorePath>().expect("a store path"))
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

// Version 3, then the topology: one host and its id; the log, one object host and one builder,
// each by name; and one topic with its one writer, by name. Then the builds: one, by its host's
// id: the derivation's `.drv` and output paths, the closure's 32 bytes, and the builder's id as a
// present option.
#[test]
fn declaration_is_the_known_answer() {
    let server = name("server");
    let roles =
        Roles::new(server.clone(), vec![server.clone()], vec![server.clone()]).expect("the roles");
    let topics = BTreeMap::from([(
        "model".parse().expect("a topic"),
        BTreeSet::from([server.clone()]),
    )]);
    let topology =
        Topology::new(BTreeMap::from([(server, id(SERVER))]), roles, topics).expect("a topology");
    let build = Build {
        derivation: nix::test_utils::derivation(
            DRV.parse().expect("a store path"),
            SYSTEM.parse().expect("a store path"),
        ),
        closure: Closure::from([0x0e; 32]),
        builder: Some(id(SERVER)),
    };
    let declaration =
        Declaration::new(topology, BTreeMap::from([(id(SERVER), build)])).expect("a declaration");
    let server = string("server");
    known(
        &declaration,
        &format!(
            "02\
             01{server}{SERVER}\
             {server}01{server}01{server}\
             01{model}01{server}\
             01{SERVER}{drv}{system}{closure}01{SERVER}",
            model = string("model"),
            drv = string(DRV),
            system = string(SYSTEM),
            closure = "0e".repeat(32),
        ),
    );
}

// A declaration's bytes whose build is of a host the topology lacks, or names a builder its roles
// lack, fail to decode: serde reads a declaration through `Declaration::new`, which refuses both.
#[test]
fn declaration_naming_another_host_fails_to_decode() {
    let server = name("server");
    let topology = Topology::new(
        BTreeMap::from([(server.clone(), id(SERVER))]),
        Roles::new(server.clone(), vec![], vec![server]).expect("the roles"),
        BTreeMap::new(),
    )
    .expect("a topology");
    let build = |builder: &str| Build {
        derivation: nix::test_utils::derivation(
            DRV.parse().expect("a store path"),
            SYSTEM.parse().expect("a store path"),
        ),
        closure: Closure::from([0x0e; 32]),
        builder: Some(id(builder)),
    };
    let refusal = Declaration::new(
        topology.clone(),
        BTreeMap::from([(id(GHOST), build(SERVER))]),
    )
    .expect_err("a build of a host outside the topology");
    assert_eq!(
        refusal.to_string(),
        format!("expected the build of a host of the topology, found a build of `{GHOST}`")
    );
    let refusal = Declaration::new(
        topology.clone(),
        BTreeMap::from([(id(SERVER), build(GHOST))]),
    )
    .expect_err("a builder outside the roles");
    assert_eq!(
        refusal.to_string(),
        format!(
            "expected the build of `server` to name a builder of the topology, found `{GHOST}`"
        )
    );

    let bytes = Declaration::new(topology, BTreeMap::from([(id(SERVER), build(SERVER))]))
        .expect("a declaration")
        .encode();
    let (server, ghost) = (hex::decode(SERVER), hex::decode(GHOST));
    let (server, ghost) = (server.expect("an id"), ghost.expect("an id"));
    let replaced = |occurrence: usize| {
        let mut bytes = bytes.clone();
        let ids = bytes.windows(server.len()).enumerate();
        let mut ids = ids.filter(|(_, window)| *window == server);
        let at = ids.nth(occurrence).expect("the id").0;
        bytes[at..at + ghost.len()].copy_from_slice(&ghost);
        bytes
    };
    // The ids in order: the host's, the build's host's, the build's builder's.
    for occurrence in [1, 2] {
        let refusal = Declaration::decode(&replaced(occurrence)).expect_err("a broken relation");
        assert!(
            matches!(refusal, identity::Error::Decode { .. }),
            "{refusal}"
        );
    }
}

// Version 2, the host's id, the declaration's offset, then the result: `Ok` and the closure's 32
// bytes, or `Err` and its reason.
#[test]
fn deploy_is_the_known_answer() {
    let host = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716";
    let built = Deploy {
        host: host.parse().expect("an id"),
        declaration: Offset::from(300),
        result: Ok(Closure::from([0x0c; 32])),
    };
    known(&built, &format!("01{host}ac0200{}", "0c".repeat(32)));
    let failed = Deploy {
        result: Err("build failed".into()),
        ..built
    };
    known(
        &failed,
        &format!("01{host}ac0201{}", string("build failed")),
    );
}

// Version 2, the system, the result as `Ok` or as `Err` and its reason, then the belmont as its
// text.
#[test]
fn status_is_the_known_answer() {
    let switched = Status {
        system: system(),
        result: Ok(()),
        belmont: Version::new(0, 52, 0),
    };
    known(
        &switched,
        &format!("01{}00{}", string(SYSTEM), string("0.52.0")),
    );
    let failed = Status {
        system: system(),
        result: Err("activation failed".into()),
        belmont: Version::new(0, 52, 0),
    };
    known(
        &failed,
        &format!(
            "01{}01{}{}",
            string(SYSTEM),
            string("activation failed"),
            string("0.52.0")
        ),
    );
}

// Version 1 of a status, which belmont wrote up to 0.52.0: the system, then the result. A status
// reads from it as an older belmont's, and writes to it without its belmont.
#[test]
fn status_of_the_version_before_is_the_known_answer() {
    let bytes = format!("00{}01{}", string(SYSTEM), string("activation failed"));
    let before = v1::Status {
        system: system(),
        result: Err("activation failed".into()),
    };
    known(&before, &bytes);
    let status = Status {
        system: system(),
        result: Err("activation failed".into()),
        belmont: Version::new(0, 51, 0),
    };
    let read = Status::decode(&hex::decode(&bytes).expect("the vector is hex"));
    assert_eq!(read.expect("the version before decodes"), status);
    let newer = Status {
        belmont: Version::new(0, 52, 0),
        ..status
    };
    assert_eq!(hex::encode(newer.encode_previous()), bytes);
}

// The version, the unit, the priority as its number, the time as microseconds since the epoch in
// postcard's zigzag varint, then the message.
#[test]
fn diagnostic_is_the_known_answer() {
    let diagnostic = Diagnostic {
        unit: "belmont.service".into(),
        priority: Priority::Warning,
        time: "2026-11-18T09:30:00.123456Z".parse().expect("a time"),
        message: "building".into(),
    };
    known(
        &diagnostic,
        &format!(
            "00{}04{}{}",
            string("belmont.service"),
            "80e1e0fab4a2b006",
            string("building")
        ),
    );
}
