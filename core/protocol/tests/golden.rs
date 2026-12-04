//! The records are known answers: each one's bytes are the version, then postcard's encoding of
//! its fields, framed by hand below.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Format, Host, Id, Name};
use log::Offset;
use nix::{StorePath, System};
use protocol::{
    Build, Closure, Counts, Declaration, Deploy, Diagnostic, Priority, Progress, Roles, Stage,
    Status, Topology, Version, app,
};

/// The toplevel of declaration's fixture host `dev-3`, as this cycle's evaluation gave it.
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

// Version 1, as every locket since its first reads and writes it, then the topology: one host
// and its id; the log, one object host and one builder, each by name; and the empty map where
// version 1 held declared topics, which no locket wrote. Then the builds: one, by its host's id:
// the derivation's `.drv` and output paths, the closure's 32 bytes, and the builder's id as a
// present option. A topology whose map of topics holds one fails to decode.
#[test]
fn declaration_is_the_known_answer() {
    let server = name("server");
    let roles = Roles::new(vec![server.clone()], vec![server.clone()]).expect("the roles");
    let topology =
        Topology::new(BTreeMap::from([(server, id(SERVER))]), roles).expect("a topology");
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
            "00\
             01{server}{SERVER}\
             {server}01{server}01{server}\
             00\
             01{SERVER}{drv}{system}{closure}01{SERVER}",
            drv = string(DRV),
            system = string(SYSTEM),
            closure = "0e".repeat(32),
        ),
    );
    let stated = format!(
        "00\
         01{server}{SERVER}\
         {server}01{server}01{server}\
         01{model}01{server}\
         01{SERVER}{drv}{system}{closure}01{SERVER}",
        model = string("model"),
        drv = string(DRV),
        system = string(SYSTEM),
        closure = "0e".repeat(32),
    );
    let bytes = hex::decode(stated).expect("the vector is hex");
    let refused = Declaration::decode(&bytes).expect_err("a topology stating a topic");
    assert!(
        matches!(refused, identity::Error::Decode { .. }),
        "{refused}"
    );
}

// Version 2, a declaration that states its relay: version 1's fields (a topology of one host,
// the log's and the object host, no builder and no topics, and no builds), then the relay as an
// option of its URL's string; n0's relays are the absent option. A declaration that states none
// is version 1's bytes, and both decode.
#[test]
fn a_declaration_stating_its_relay_is_version_2() {
    let server = name("server");
    let roles = Roles::new(vec![server.clone()], vec![]).expect("the roles");
    let topology =
        Topology::new(BTreeMap::from([(server, id(SERVER))]), roles).expect("a topology");
    let declaration = Declaration::new(topology, BTreeMap::new()).expect("a declaration");
    let server = string("server");
    let fields = format!("01{server}{SERVER}{server}01{server}000000");
    known(&declaration, &format!("00{fields}"));
    assert_eq!(declaration.relay(), None);
    let url = "https://relay.example.org/";
    let relayed = declaration
        .clone()
        .with_relay(Some(url.parse().expect("a URL")));
    known(&relayed, &format!("01{fields}01{}", string(url)));
    assert_eq!(
        relayed.relay().flatten().map(|relay| relay.as_str()),
        Some(url)
    );
    let n0 = declaration.with_relay(None);
    known(&n0, &format!("01{fields}00"));
    assert_eq!(n0.relay(), Some(None));
    let later = hex::decode(format!("02{fields}00")).expect("the vector is hex");
    let refused = Declaration::decode(&later).expect_err("version 3");
    assert!(
        matches!(refused, identity::Error::Version { found: 3, .. }),
        "{refused}"
    );
}

// A declaration's bytes whose build is of a host the topology lacks, or names a builder its roles
// lack, fail to decode: serde reads a declaration through `Declaration::new`, which refuses both.
#[test]
fn declaration_naming_another_host_fails_to_decode() {
    let server = name("server");
    let topology = Topology::new(
        BTreeMap::from([(server.clone(), id(SERVER))]),
        Roles::new(vec![server.clone()], vec![server]).expect("the roles"),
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
        format!("build of unknown host `{GHOST}`")
    );
    let refusal = Declaration::new(
        topology.clone(),
        BTreeMap::from([(id(SERVER), build(GHOST))]),
    )
    .expect_err("a builder outside the roles");
    assert_eq!(
        refusal.to_string(),
        format!("unknown builder `{GHOST}` for build of `server`")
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

// Version 1, the host's id, the declaration's offset, then the result: `Ok` and the closure's 32
// bytes, or `Err` and its reason.
#[test]
fn deploy_is_the_known_answer() {
    let host = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716";
    let built = Deploy {
        host: host.parse().expect("an id"),
        declaration: Offset::from(300),
        result: Ok(Closure::from([0x0c; 32])),
    };
    known(&built, &format!("00{host}ac0200{}", "0c".repeat(32)));
    let failed = Deploy {
        result: Err("build failed".into()),
        ..built
    };
    known(
        &failed,
        &format!("00{host}ac0201{}", string("build failed")),
    );
}

// Version 1, the system, the result as `Ok` or as `Err` and its reason, then the locket as its
// text.
#[test]
fn status_is_the_known_answer() {
    let switched = Status {
        system: system(),
        result: Ok(()),
        locket: Version::new(0, 52, 0),
    };
    known(
        &switched,
        &format!("00{}00{}", string(SYSTEM), string("0.52.0")),
    );
    let failed = Status {
        system: system(),
        result: Err("activation failed".into()),
        locket: Version::new(0, 52, 0),
    };
    known(
        &failed,
        &format!(
            "00{}01{}{}",
            string(SYSTEM),
            string("activation failed"),
            string("0.52.0")
        ),
    );
}

// The version, the unit, the priority as its number, the time as microseconds since the epoch in
// postcard's zigzag varint, then the message.
#[test]
fn diagnostic_is_the_known_answer() {
    let diagnostic = Diagnostic {
        unit: "locket.service".into(),
        priority: Priority::Warning,
        time: "2026-11-18T09:30:00.123456Z".parse().expect("a time"),
        message: "building".into(),
    };
    known(
        &diagnostic,
        &format!(
            "00{}04{}{}",
            string("locket.service"),
            "80e1e0fab4a2b006",
            string("building")
        ),
    );
}

// Version 1, the host's id, the declaration's offset, the stage as its index in build, fetch,
// switch and confirm, then the counts: absent, or present with what is done, the total and the
// unit as its index in derivations and bytes.
#[test]
fn progress_is_the_known_answer() {
    let building = Progress {
        host: id(GHOST),
        declaration: Offset::from(300),
        stage: Stage::Build,
        counts: Some(Counts::derivations(14, 112)),
    };
    known(&building, &format!("00{GHOST}ac0200010e7000"));
    let fetching = Progress {
        stage: Stage::Fetch,
        counts: Some(Counts::bytes(1_288_490_189, 3_113_851_290)),
        ..building.clone()
    };
    known(
        &fetching,
        &format!("00{GHOST}ac020101cd99b3e6049ab3e6cc0b01"),
    );
    for (stage, index) in [(Stage::Switch, "02"), (Stage::Confirm, "03")] {
        let uncounted = Progress {
            stage,
            counts: None,
            ..building.clone()
        };
        known(&uncounted, &format!("00{GHOST}ac02{index}00"));
    }
}

// Version 2, the key as bytes with their length, the value as an option of its WAVE text, then
// the blobs: their count and each hash's 32 bytes. A deleted key's value is `None`.
#[test]
fn entry_is_the_known_answer() {
    let entry = app::Entry {
        key: b"page".to_vec(),
        value: Some("\"two\"".to_owned()),
        blobs: vec![iroh_blobs::Hash::from_bytes([0x0b; 32])],
    };
    known(
        &entry,
        &format!(
            "01{}01{}01{}",
            string("page"),
            string("\"two\""),
            "0b".repeat(32)
        ),
    );
    let deleted = app::Entry {
        value: None,
        blobs: Vec::new(),
        ..entry
    };
    known(&deleted, &format!("01{}0000", string("page")));
}

// Version 2, the input, the handled and the committed offsets as varints, then the topics: their
// count and each as its text.
#[test]
fn position_is_the_known_answer() {
    let position = app::Position {
        input: "feed/items".to_owned(),
        handled: Offset::from(300),
        committed: Offset::from(200),
        topics: ["site/pages".to_owned()].into(),
    };
    known(
        &position,
        &format!(
            "01{}ac02c80101{}",
            string("feed/items"),
            string("site/pages")
        ),
    );
}

// Version 1, then the apps: their count and each name; then the failed apps: their count, and
// each app's name and why.
#[test]
fn load_is_the_known_answer() {
    known(&app::Load::default(), "000000");
    let failed = app::Load {
        apps: BTreeSet::from([name("site")]),
        failed: BTreeMap::from([(name("site"), "no component".to_owned())]),
    };
    known(
        &failed,
        &format!(
            "0001{}01{}{}",
            string("site"),
            string("site"),
            string("no component")
        ),
    );
}

// The previous release's daemon reads what this build appends on its way to the next system: the
// `Declaration` that names it, the `Deploy` that carries its closure, and the `Status` a log's
// holder waits for before it hands the log over. Each record this build writes is the bytes the
// last tagged release, v1.1.1, writes and reads for the same value, framed as its known answers
// frame them. A declaration of two store hosts holds the log's host and both as object hosts, in
// order of name. Updated at each release, to that release's known answers.
#[test]
fn previous_release_reads_what_this_build_appends() {
    let (server, dev) = (name("server"), name("dev"));
    let roles =
        Roles::new(vec![server.clone(), dev.clone()], vec![server.clone()]).expect("the roles");
    let hosts = BTreeMap::from([(server, id(SERVER)), (dev, id(GHOST))]);
    let topology = Topology::new(hosts, roles).expect("a topology");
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
    let (server, dev) = (string("server"), string("dev"));
    let released = format!(
        "00\
         02{dev}{GHOST}{server}{SERVER}\
         {server}02{dev}{server}01{server}\
         00\
         01{SERVER}{drv}{system}{closure}01{SERVER}",
        drv = string(DRV),
        system = string(SYSTEM),
        closure = "0e".repeat(32),
    );
    assert_eq!(hex::encode(declaration.encode()), released);

    let deploy = Deploy {
        host: id(GHOST),
        declaration: Offset::from(300),
        result: Ok(Closure::from([0x0c; 32])),
    };
    let released = format!("00{GHOST}ac0200{}", "0c".repeat(32));
    assert_eq!(hex::encode(deploy.encode()), released);

    let status = Status {
        system: system(),
        result: Ok(()),
        locket: Version::new(0, 52, 0),
    };
    let released = format!("00{}00{}", string(SYSTEM), string("0.52.0"));
    assert_eq!(hex::encode(status.encode()), released);
}

// A run is version 1, then the job's offset and the state's variant: `Taken` is variant 0; a
// `Finished` run's log hash and its result follow its variant 1, an `Ok` of no closures here.
#[test]
fn run_is_the_known_answer() {
    use protocol::job::{Run, State};

    let taken = Run {
        job: Offset::from(3),
        state: State::Taken,
    };
    known(&taken, "000300");
    let finished = Run {
        job: Offset::from(3),
        state: State::Finished {
            log: iroh_blobs::Hash::from_bytes([0x0e; 32]),
            result: Ok(Vec::new()),
        },
    };
    known(&finished, &format!("000301{}0000", "0e".repeat(32)));
}
