//! A component and its world: its imports are linked within the world the declaration specifies,
//! the interfaces every component has need no grant, its instance is bounded by its memory,
//! `wasi:cli/run` is called when its instance starts, and an app that uses only WASI runs
//! unchanged.

use std::assert_matches;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use schema::declaration::{Declaration, World};
use schema::kernel::{Declare, Ended, State};
use schema::native;
use schema::test::GUEST;
use schema::{Name, Placement};
use tests::guests::test::probe::probe::{Allocate, Arguments, Now, Random, Settings};
use tests::{LOCKET, Sim, each_seed};

/// The directory, below a host's root, where the guest `run` appends a line on each run, as
/// defined in `tests/guests/run`.
const DATA: &str = "data";

/// The memory limit a test sets on the probe's instance. It has room for the instance and for
/// [`HELD`], but not for twice [`HELD`].
const MEMORY: u64 = 16 << 20;

/// The memory a test has the probe allocate within [`MEMORY`].
const HELD: u64 = 4 << 20;

/// An interface of `wasi:filesystem` the probe imports.
const PREOPENS: &str = "wasi:filesystem/preopens@0.3.2";

/// Another interface of `wasi:filesystem` the probe imports.
const DESCRIPTORS: &str = "wasi:filesystem/types@0.3.2";

/// The `component.toml` of an app that configures only its memory.
const PLAIN: &str = "memory = \"64 MiB\"\n";

/// The `component.toml` of the guest `run`, granted to write `/data`.
const RUNS: &str = r#"
memory = "64 MiB"

[grants]
filesystem = { "/data" = "write" }
"#;

/// Returns the `locket.toml` of the canonical locket with the app `name` of the flake
/// `github:test/<source>` on `guest`.
fn with_app(name: &str, source: &str) -> String {
    format!(
        "{LOCKET}\n[apps.{name}]\nsource = \"github:test/{source}\"\nhosts = [\"guest\"]\nhostnames = []\n"
    )
}

/// Returns the component `component` on `guest`.
fn placed(component: &str) -> Placement {
    Placement {
        component: component.parse().expect("a component's name"),
        host: GUEST,
    }
}

/// Starts the canonical locket with the app `probe` on `guest`, whose `component.toml` is
/// `component`. Returns the simulation and the probe.
async fn probed(component: &str) -> (Sim, Placement) {
    let sim = Sim::builder(&with_app("probe", "probe"))
        .app("github:test/probe", "probe", component)
        .start()
        .await;
    (sim, placed("probe"))
}

/// Returns the state of `placement` in its host's status once `holds` returns true for it.
async fn state(sim: &Sim, placement: &Placement, holds: impl Fn(&State) -> bool) -> State {
    sim.until(async || {
        let status = sim.host(&placement.host).status();
        let state = status.components.get(&placement.component)?;
        holds(state).then(|| state.clone())
    })
    .await
}

/// Sends `guest` the running declaration at the next serial, with the probe's world edited by
/// `edit` into a world that its `world.wit` does not declare.
async fn unstated_world(sim: &Sim, probe: &Placement, edit: impl FnOnce(&mut World)) {
    let signed = sim.unstated(|declaration: &mut Declaration| {
        declaration.serial += 1;
        let component = declaration.components.get_mut(&probe.component);
        edit(&mut component.expect("the probe is declared").world);
    });
    let kernel = Placement {
        component: Name::from_static(native::KERNEL),
        host: GUEST,
    };
    let handed = sim.operator().call(&kernel, Declare { signed }).await;
    assert_matches!(handed, Ok(_));
}

#[test]
fn an_import_the_world_does_not_list_fails_the_link() {
    each_seed(async || {
        let (sim, probe) = probed(PLAIN).await;
        unstated_world(&sim, &probe, |world| world.imports.clear()).await;
        let failed = state(&sim, &probe, |state| *state != State::Running).await;
        assert_matches!(failed, State::Replacing(Some(Ended::Link(_))));
    });
}

#[test]
fn a_world_that_lists_one_interface_of_a_package_admits_no_other() {
    each_seed(async || {
        let (sim, probe) = probed(PLAIN).await;
        unstated_world(&sim, &probe, |world| {
            assert!(world.imports.contains(&PREOPENS.to_owned()));
            world.imports.retain(|import| import != DESCRIPTORS);
        })
        .await;
        let failed = state(&sim, &probe, |state| *state != State::Running).await;
        assert_matches!(
            failed,
            State::Replacing(Some(Ended::Link(reason))) if reason.contains(DESCRIPTORS)
        );
    });
}

#[test]
fn clocks_random_and_cli_need_no_grant() {
    each_seed(async || {
        let (sim, probe) = probed(PLAIN).await;
        let operator = sim.operator();
        let before = sim.now();
        let now = operator.call(&probe, Now).await.expect("the time");
        let now = Duration::new(now.seconds.cast_unsigned(), now.nanoseconds);
        assert!((before..=sim.now()).contains(&now));
        let random = operator.call(&probe, Random { length: 16 }).await;
        assert_matches!(random, Ok(bytes) if bytes.len() == 16);
        assert_eq!(operator.call(&probe, Arguments).await, Ok(Vec::new()));
    });
}

#[test]
fn a_component_reads_its_settings_and_the_kernels() {
    each_seed(async || {
        let (sim, probe) = probed(&format!("{PLAIN}\n[settings]\ncolour = \"blue\"\n")).await;
        let root = schema::test::root(sim.seed());
        let id = root.child(&schema::test::LOCKET).id().to_string();
        let kernels = [
            ("colour", "blue"),
            ("host", "guest"),
            ("locket", "test"),
            ("locket-id", &id),
        ];
        let kernels = kernels.map(|(name, value)| (name.to_owned(), value.to_owned()));
        let settings = sim.operator().call(&probe, Settings).await;
        let read = settings.map(|settings| settings.map(BTreeMap::from_iter));
        assert_eq!(read, Ok(Ok(BTreeMap::from(kernels))));
    });
}

#[test]
fn an_instance_is_bounded_by_its_memory() {
    each_seed(async || {
        let (sim, probe) = probed(&format!("memory = \"{} MiB\"\n", MEMORY >> 20)).await;
        let operator = sim.operator();
        assert_eq!(operator.call(&probe, Allocate { size: HELD }).await, Ok(()));
        let past = operator.call(&probe, Allocate { size: MEMORY }).await;
        assert_matches!(past, Err(schema::Error::Retry(_)));
        let state = state(&sim, &probe, |state| *state != State::Running).await;
        assert_matches!(state, State::Restarting(Ended::Trap(_)));
    });
}

/// Starts the canonical locket with the app `run` on `guest`, from the flake `github:test/run`,
/// with `github:test/run-again` also configured. Each flake is the guest `run` granted `/data`,
/// which exists on the host's disk.
async fn running() -> Sim {
    let sim = Sim::builder(&with_app("run", "run"))
        .app("github:test/run", "run", RUNS)
        .app("github:test/run-again", "run", RUNS)
        .undeclared()
        .start()
        .await;
    let data = sim.host(&GUEST).directories().root.join(DATA);
    std::fs::create_dir_all(data).expect("the host's directory is made");
    sim.deploy().await;
    sim
}

/// Returns the contents of `guest`'s `/data/runs`, which has one line for each run of the guest
/// `run`.
fn runs(sim: &Sim) -> Option<Vec<u8>> {
    sim.host(&GUEST).files(DATA).remove(Path::new("runs"))
}

#[test]
fn run_is_called_once_the_instance_starts() {
    each_seed(async || {
        let sim = running().await;
        sim.until(async || runs(&sim)).await;
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert_eq!(runs(&sim).as_deref(), Some(&b"run\n"[..]));
    });
}

#[test]
fn a_run_component_runs_again_when_its_statement_changes() {
    each_seed(async || {
        let sim = running().await;
        sim.until(async || runs(&sim)).await;
        sim.write("locket.toml", &with_app("run", "run-again"))
            .await;
        sim.deploy().await;
        let again = sim.until(async || runs(&sim).filter(|runs| runs != b"run\n"));
        assert_eq!(again.await, b"run\nrun\n");
    });
}

#[test]
fn an_app_of_wasi_alone_runs_unchanged() {
    each_seed(async || {
        let sim = Sim::new(LOCKET).await;
        let request = http::Request::get("https://example.org/").body(bytes::Bytes::new());
        let response = sim.https(request.expect("a request")).await;
        assert_eq!(response.status(), http::StatusCode::OK);
    });
}
