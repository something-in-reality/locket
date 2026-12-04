//! Each record's `Display`: one line, the error of a failed result escaped onto it.

use std::collections::BTreeMap;

use control::{
    Build, Closure, Counts, Declaration, Diagnostic, Grant, Priority, Progress, Roles, Stage,
    Status, Topology, Unit,
};
use identity::{Host, Id, Name};
use log::Offset;
use nix::{StorePath, System};

const SYSTEM: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11pre-git";
const DRV: &str = "/nix/store/0lr3b4cs3qb5mq3xd3gk7mhvffkf8p7a-nixos-system-dev-3-26.11pre-git.drv";
const DEV_3: &str = "493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716";
const SERVER: &str = "6a35dfdf21c63fe1292e01d2ac3ddc9174b6f7a456bead63d2c4f848189c6d4b";

fn system() -> System {
    nix::test_utils::system(SYSTEM.parse::<StorePath>().expect("a store path"))
}

fn closure(byte: u8) -> Closure {
    Closure::from([byte; 32])
}

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

fn id(text: &str) -> Id<Host> {
    text.parse().expect("an id")
}

#[test]
fn declaration_names_each_hosts_system_and_platform() {
    let roles = Roles::new(vec![name("server")]).expect("the roles");
    let builder = |host: &str, unit: &str| Unit {
        host: id(host),
        name: name(Unit::BUILDER),
        id: unit.parse().expect("an id"),
        grant: Grant::default(),
    };
    let topology = Topology::new(
        BTreeMap::from([(name("server"), id(SERVER)), (name("dev-3"), id(DEV_3))]),
        roles,
        vec![
            builder(
                SERVER,
                "cbdd267a8f54f2b49e5df83dc171809e1f918327031eb449e03516d0ebb4c53f",
            ),
            builder(
                DEV_3,
                "f461c35ac4d3c7db3d0d1d1bffe55415d8b490b55539da522950f01da5d9966d",
            ),
        ],
    )
    .expect("a topology");
    let build = |platform| Build {
        derivation: nix::test_utils::derivation(
            DRV.parse().expect("a store path"),
            SYSTEM.parse().expect("a store path"),
        ),
        closure: closure(0x0e),
        platform,
    };
    let declaration = Declaration::new(
        topology,
        BTreeMap::from([
            (id(SERVER), build(nix::Platform::X86_64Linux)),
            (id(DEV_3), build(nix::Platform::Aarch64Linux)),
        ]),
    )
    .expect("a declaration");
    assert_eq!(
        declaration.to_string(),
        format!("hosts dev-3: {SYSTEM} on aarch64-linux, server: {SYSTEM} on x86_64-linux")
    );
}

// A progress names its host, declaration and stage, then its counts: derivations as numbers,
// bytes in the binary unit of the total with one decimal.
#[test]
fn progress_names_its_stage_and_counts() {
    let building = Progress {
        host: id(DEV_3),
        declaration: Offset::from(300),
        stage: Stage::Build,
        counts: Some(Counts {
            done: 14,
            total: 112,
        }),
    };
    assert_eq!(
        building.to_string(),
        format!("{DEV_3} toward declaration 300: build 14 / 112")
    );
    let switching = Progress {
        stage: Stage::Switch,
        counts: None,
        ..building.clone()
    };
    assert_eq!(
        switching.to_string(),
        format!("{DEV_3} toward declaration 300: switch")
    );
    for (done, total, expected) in [
        (1_288_490_189, 3_113_851_290, "1.2 / 2.9 GiB"),
        (512, 1023, "512.0 / 1023.0 B"),
        (0, 1024, "0.0 / 1.0 KiB"),
        (0, 0, "0.0 / 0.0 B"),
    ] {
        let fetching = Progress {
            stage: Stage::Fetch,
            counts: Some(Counts { done, total }),
            ..building.clone()
        };
        let line = format!("{DEV_3} toward declaration 300: fetch {expected}");
        assert_eq!(fetching.to_string(), line);
    }
}

#[test]
fn status_names_its_system_or_failed_switch() {
    let switched = Status::new(system(), Ok(()));
    assert_eq!(switched.to_string(), format!("running {SYSTEM}"));
    let failed = Status::new(system(), Err("activation failed\n".into()));
    assert_eq!(
        failed.to_string(),
        format!("failed to switch to {SYSTEM}: activation failed\\n")
    );
}

// A diagnostic reads as its unit and priority, and its message escaped onto one line; a priority
// reads back from its spelling.
#[test]
fn diagnostic_reads_as_a_journal_line() {
    let diagnostic = Diagnostic {
        unit: "locket-switch.service".into(),
        priority: Priority::Error,
        time: "2026-11-18T09:30:00.9Z".parse().expect("a time"),
        message: "activation failed\nexit status 4".into(),
    };
    assert_eq!(
        diagnostic.to_string(),
        "locket-switch.service err: activation failed\\nexit status 4"
    );
    assert_eq!("warning".parse::<Priority>(), Ok(Priority::Warning));
    assert_eq!(Priority::from_repr(6), Some(Priority::Informational));
}
