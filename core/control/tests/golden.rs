//! The records are known answers: each one's bytes are its format's version, 1, encoded as 0,
//! then postcard's encoding of its fields, framed by hand below.

use std::collections::BTreeMap;

use control::job::{Job, Run, State, Target};
use control::{
    Build, Closure, Counts, Declaration, Diagnostic, Grant, Priority, Progress, Roles, Stage,
    Status, Topology, Unit, Version,
};
use identity::{Format, Id, Name};
use log::Offset;
use nix::{StorePath, System};

/// The toplevel of declaration's fixture host `dev-3`.
const SYSTEM: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11pre-git";

/// The derivation of [`SYSTEM`].
const DRV: &str = "/nix/store/0lr3b4cs3qb5mq3xd3gk7mhvffkf8p7a-nixos-system-dev-3-26.11pre-git.drv";

/// The id of host `server`.
const SERVER: &str = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";

/// The id of host `dev-3`, and of no host a topology here names.
const GHOST: &str = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716";

/// The id of unit `runner` of `server`.
const RUNNER: &str = "9f0d2e549fc723b164b3c05c01a596407725b4ba9090fed7e96c1650be296f93";

/// The id of unit `builder` of `server`.
const BUILDER: &str = "cbdd267a8f54f2b49e5df83dc171809e1f918327031eb449e03516d0ebb4c53f";

fn id<L: identity::Level>(text: &str) -> Id<L> {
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

/// The topology of `server`, its store host, running the unit `runner` and, with `builder`, the
/// unit `builder`.
fn topology(builder: bool) -> Topology {
    let server = name("server");
    let roles = Roles::new(vec![server.clone()]).expect("the roles");
    let runner = Unit {
        host: id(SERVER),
        name: name("runner"),
        id: id(RUNNER),
        grant: Grant {
            append: vec!["runner".parse().expect("a prefix")],
            read: vec!["feed/items".parse().expect("a prefix")],
            serves: vec![net::Alpn::from_static("locket/http/1")],
        },
    };
    let builder_unit = Unit {
        host: id(SERVER),
        name: name(Unit::BUILDER),
        id: id(BUILDER),
        grant: Grant::default(),
    };
    let units = [runner]
        .into_iter()
        .chain(builder.then_some(builder_unit))
        .collect();
    let hosts = BTreeMap::from([(server, id(SERVER))]);
    Topology::new(hosts, roles, units).expect("a topology")
}

/// The build of `server`'s system.
fn build() -> Build {
    Build {
        derivation: nix::test_utils::derivation(
            DRV.parse().expect("a store path"),
            SYSTEM.parse().expect("a store path"),
        ),
        closure: Closure::from([0x0e; 32]),
        platform: nix::Platform::Aarch64Linux,
    }
}

/// The declaration of [`topology`], with `builder`, and of [`build`].
fn declaration() -> Declaration {
    let builds = BTreeMap::from([(id(SERVER), build())]);
    Declaration::new(topology(true), builds).expect("a declaration")
}

// The topology: one host by name and id; the store hosts, each by name; the
// units: each its host's id, its name, its id, and its grant's appended and read prefixes and
// served ALPNs, each as its text. Then the builds, by their host's id: the derivation's `.drv`
// and output paths, the closure's 32 bytes, and the platform's name. Then the
// relay, an option of its URL's text; n0's relays are the absent option.
#[test]
fn declaration_is_the_known_answer() {
    let server = string("server");
    let fields = format!(
        "01{server}{SERVER}\
         01{server}\
         02{SERVER}{builder}{BUILDER}000000\
         {SERVER}{runner}{RUNNER}01{prefix}01{read}01{alpn}\
         01{SERVER}{drv}{system}{closure}{platform}",
        runner = string("runner"),
        builder = string("builder"),
        prefix = string("runner"),
        read = string("feed/items"),
        alpn = string("locket/http/1"),
        drv = string(DRV),
        system = string(SYSTEM),
        closure = "0e".repeat(32),
        platform = string("aarch64-linux"),
    );
    known(&declaration(), &format!("00{fields}00"));
    let url = "https://relay.example.org/";
    let relayed = declaration().with_relay(Some(url.parse().expect("a URL")));
    known(&relayed, &format!("00{fields}01{}", string(url)));
}

// A declaration's bytes whose build is of a host the topology lacks, or whose unit runs on one,
// fail to decode: serde reads a declaration through `Topology::new` and `Declaration::new`.
#[test]
fn declaration_naming_another_host_fails_to_decode() {
    let bytes = declaration().encode();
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
    // The ids in order: the host's, each unit's host's, the build's host's.
    for occurrence in [1, 2, 3] {
        let refusal = Declaration::decode(&replaced(occurrence)).expect_err("a broken relation");
        assert!(
            matches!(refusal, identity::Error::Decode { .. }),
            "{refusal}"
        );
    }
}

// A declaration whose build is of a platform no builder of it has is refused, naming the host and
// the platform, and so is a job of that platform; with a builder, both are taken.
#[test]
fn a_build_without_a_builder_of_its_platform_is_refused() {
    let builds = BTreeMap::from([(id(SERVER), build())]);
    let refusal = Declaration::new(topology(false), builds).expect_err("no builder");
    assert!(
        matches!(&refusal, control::Error::Unbuildable { host, platform: nix::Platform::Aarch64Linux } if host.as_str() == "server"),
        "{refusal}"
    );

    let declaration = declaration();
    let target = vec![build().target()];
    let refusal = Job::submit(&declaration, nix::Platform::Aarch64Darwin, target.clone());
    let refusal = refusal.expect_err("no darwin builder");
    assert!(
        matches!(
            refusal,
            control::Error::NoBuilder {
                platform: nix::Platform::Aarch64Darwin
            }
        ),
        "{refusal}"
    );
    Job::submit(&declaration, nix::Platform::Aarch64Linux, target)
        .expect("a builder of the platform");
}

// The system, the result as `Ok` or as `Err` and its reason, then the locket's version as its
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
        result: Err("activation failed".into()),
        ..switched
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

// The unit, the priority as its number, the time as microseconds since the epoch in postcard's
// zigzag varint, then the message.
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

// The host's id, the declaration's offset, the stage as its index in build, fetch, switch and
// confirm, then the counts: absent, or present with what is done and the total.
#[test]
fn progress_is_the_known_answer() {
    let building = Progress {
        host: id(GHOST),
        declaration: Offset::from(300),
        stage: Stage::Build,
        counts: Some(Counts {
            done: 14,
            total: 112,
        }),
    };
    known(&building, &format!("00{GHOST}ac0200010e70"));
    for (stage, index) in [(Stage::Switch, "02"), (Stage::Confirm, "03")] {
        let uncounted = Progress {
            stage,
            counts: None,
            ..building.clone()
        };
        known(&uncounted, &format!("00{GHOST}ac02{index}00"));
    }
}

// A job's variant: `Submitted` is variant 0, then its platform's index and its targets, each a
// derivation's `.drv` and output paths and its closure; `Withdrawn` is variant 1, then the job's
// offset.
#[test]
fn job_is_the_known_answer() {
    let submitted = Job::Submitted {
        platform: nix::Platform::Aarch64Linux,
        targets: vec![Target {
            derivation: nix::test_utils::derivation(
                DRV.parse().expect("a store path"),
                SYSTEM.parse().expect("a store path"),
            ),
            closure: Closure::from([0x0d; 32]),
        }],
    };
    let encoded = hex::encode(submitted.encode());
    let targets = format!("01{}{}{}", string(DRV), string(SYSTEM), "0d".repeat(32));
    assert!(encoded.starts_with("0000"), "{encoded}");
    assert!(encoded.ends_with(&targets), "{encoded}");
    assert_eq!(Job::decode(&submitted.encode()).expect("a job"), submitted);
    let withdrawn = Job::Withdrawn {
        job: Offset::from(3),
    };
    known(&withdrawn, "000103");
}

// A run: the job's offset and the state's variant: `Taken` is variant 0; a `Finished` run's log
// hash and its result follow its variant 1, an `Ok` of no closures here; a `Progress` run's
// target, counts and line follow its variant 2.
#[test]
fn run_is_the_known_answer() {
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
    let progress = Run {
        job: Offset::from(3),
        state: State::Progress {
            target: 1,
            counts: Counts {
                done: 14,
                total: 112,
            },
            line: Some("cc".into()),
        },
    };
    known(&progress, &format!("000302010e7001{}", string("cc")));
}
