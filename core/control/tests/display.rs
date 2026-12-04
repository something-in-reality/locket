//! The text a person reads: each record's line, the error of a failed result escaped onto it, and
//! each refusal's message.

use std::collections::BTreeMap;

use control::{
    Build, Closure, Counts, Declaration, Diagnostic, Error, Grant, Prefix, Priority, Progress,
    Roles, Stage, Status, Topology, Unit,
};
use expect_test::expect;
use identity::{Host, Id, Name};
use log::Offset;
use nix::{Platform, StorePath, System};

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

/// The declaration of `server`, its store host, and `dev-3`, each running its builder, with a
/// build of each.
fn declaration() -> Declaration {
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
    let builds = BTreeMap::from([
        (id(SERVER), build(Platform::X86_64Linux)),
        (id(DEV_3), build(Platform::Aarch64Linux)),
    ]);
    Declaration::new(topology, builds).expect("a declaration")
}

/// A progress of `dev-3` toward the declaration at 300 in `stage`, with `counts`.
fn progress(stage: Stage, counts: Option<Counts>) -> Progress {
    Progress {
        host: id(DEV_3),
        declaration: Offset::from(300),
        stage,
        counts,
    }
}

// A declaration names each host's system and platform; a progress its host, declaration and
// stage, then its counts; a status its system or its failed switch; a diagnostic its unit and
// priority. A message's line breaks are escaped onto the record's one line.
#[test]
fn each_record_renders_on_one_line() {
    let building = Counts {
        done: 14,
        total: 112,
    };
    let diagnostic = Diagnostic {
        unit: "locket-switch.service".into(),
        priority: Priority::Error,
        time: "2026-11-18T09:30:00.9Z".parse().expect("a time"),
        message: "activation failed\nexit status 4".into(),
    };
    let lines = [
        declaration().to_string(),
        progress(Stage::Build, Some(building)).to_string(),
        progress(Stage::Switch, None).to_string(),
        Status::new(system(), Ok(())).to_string(),
        Status::new(system(), Err("activation failed\n".into())).to_string(),
        diagnostic.to_string(),
    ];
    expect![[r#"
        hosts dev-3: /nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11pre-git on aarch64-linux, server: /nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11pre-git on x86_64-linux
        493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716 toward declaration 300: build 14 / 112
        493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716 toward declaration 300: switch
        running /nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11pre-git
        failed to switch to /nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11pre-git: activation failed\n
        locket-switch.service err: activation failed\nexit status 4"#]].assert_eq(&lines.join("\n"));
}

// A fetch counts bytes in the binary unit of its total, with one decimal.
#[test]
fn fetch_counts_bytes_in_the_unit_of_the_total() {
    for (done, total, expected) in [
        (1_288_490_189, 3_113_851_290, "1.2 / 2.9 GiB"),
        (512, 1023, "512.0 / 1023.0 B"),
        (0, 1024, "0.0 / 1.0 KiB"),
        (0, 0, "0.0 / 0.0 B"),
    ] {
        let fetching = progress(Stage::Fetch, Some(Counts { done, total }));
        let line = format!("{DEV_3} toward declaration 300: fetch {expected}");
        assert_eq!(fetching.to_string(), line);
    }
}

// A priority reads back from its spelling and from its number.
#[test]
fn priority_reads_from_its_spelling_and_number() {
    assert_eq!("warning".parse::<Priority>(), Ok(Priority::Warning));
    assert_eq!(Priority::from_repr(6), Some(Priority::Informational));
}

// Each refusal of a topology, a declaration and a job names what it refuses, and a refusal a
// person can act on follows its message with its help.
#[test]
fn each_refusal_renders_as_one_clause() {
    let (unit, prefix) = (name("a"), Prefix::from_static("site"));
    let errors = [
        Error::Host {
            found: name("ghost"),
        },
        Error::NoStore,
        Error::Twice { found: name("dev") },
        Error::UnitHost {
            unit: unit.clone(),
            found: id(DEV_3),
        },
        Error::UnitTwice { unit: unit.clone() },
        Error::Granted {
            unit: unit.clone(),
            prefix: Prefix::from_static("site/pages"),
            owner: name("b"),
            other: prefix.clone(),
        },
        Error::BuilderGrant {
            host: id(DEV_3),
            prefix: prefix.clone(),
        },
        Error::Core {
            unit,
            prefix: Prefix::from_static("status"),
        },
        Error::Build { found: id(DEV_3) },
        Error::Unbuildable {
            host: name("server"),
            platform: Platform::Aarch64Linux,
        },
        Error::NoBuilder {
            platform: Platform::Aarch64Darwin,
        },
        Error::Unreplicated {
            host: name("laptop"),
        },
    ];
    let rendered: Vec<String> = errors
        .iter()
        .map(|error| match error.help() {
            Some(help) => format!("{error}\nhelp: {help}"),
            None => error.to_string(),
        })
        .collect();
    expect![[r#"
        unknown host `ghost` in `store`
        missing host in `store`
        duplicate host `dev` in `store`
        unit `a` of unknown host `493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716`
        duplicate unit `a`
        prefix `site/pages` of unit `a` overlaps prefix `site` of unit `b`
        unit `builder` of host `493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716` granted append to `site`
        prefix `status` of unit `a` overlaps a core topic
        build of unknown host `493b2d3b6138015f623f49d18125ff29d7c4bf9a16ed8ddf1277e75ef7a28716`
        no builder of platform `aarch64-linux` for host `server`
        help: set `locket.builder.enable` on a host of platform `aarch64-linux`
        no builder on `aarch64-darwin`
        host `laptop` named first in `store` holds no copy of the log
        help: add `laptop` to `store` after the first host and deploy, then name it first"#]].assert_eq(&rendered.join("\n"));
}
