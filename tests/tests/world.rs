//! A component and its world: its imports are linked within the world the declaration specifies,
//! the interfaces every component has need no connection, its instance is bounded by its memory,
//! `wasi:cli/run` is called when its instance starts, and an app that uses only WASI runs
//! unchanged.

use std::assert_matches;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use schema::Name;
use schema::declaration::{Declaration, World};
use schema::interface::filesystem::{PREOPENS, TYPES as DESCRIPTORS};
use schema::kernel::{Ended, State};
use schema::test::GUEST;
use tests::guests::probe::{Allocate, Arguments, Now, Random, Settings};
use tests::{PLAIN, Sim, each_seed, hand, locket, probed, probing, with_apps};

/// The component's directory, below a host's state directory, where the guest `run` appends a
/// line on each run, as defined in `tests/guests/run`.
const RUN: &str = "run";

/// The memory limit a test sets on the probe's instance. It has room for the instance and for
/// [`ALLOCATED`], but not for twice [`ALLOCATED`].
const MEMORY: u64 = 16 << 20;

/// The memory a test has the probe allocate within [`MEMORY`].
const ALLOCATED: u64 = 4 << 20;

/// Returns the world of the app `probe` in `declaration`.
fn world(declaration: &mut Declaration) -> &mut World {
    let probe = declaration.components.get_mut(&Name::from_static("probe"));
    &mut probe.expect("the probe is declared").instance.world
}

#[test]
fn an_import_the_world_does_not_list_fails_the_link() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), GUEST, &probing("")).await;
        hand(&sim, &GUEST, |declaration| {
            world(declaration).imports.clear()
        })
        .await;
        let failed = sim.state(&probe, |state| *state != State::Running).await;
        assert_matches!(failed, State::Replacing(Some(Ended::Link(_))));
    });
}

#[test]
fn a_world_that_lists_one_interface_of_a_package_admits_no_other() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), GUEST, &probing("")).await;
        hand(&sim, &GUEST, |declaration| {
            let world = world(declaration);
            assert!(world.imports.contains(&PREOPENS));
            world.imports.retain(|import| *import != DESCRIPTORS);
        })
        .await;
        let failed = sim.state(&probe, |state| *state != State::Running).await;
        assert_matches!(
            failed,
            State::Replacing(Some(Ended::Link(reason))) if reason.contains(DESCRIPTORS.as_str())
        );
    });
}

#[test]
fn clocks_random_and_cli_need_no_grant() {
    each_seed(async || {
        let (sim, probe) = probed(locket(), GUEST, &probing("")).await;
        let operator = sim.operator();
        let guest = sim.host(&GUEST);
        let before = guest.now();
        let now = operator.call(&probe, Now).await.expect("the time");
        let now = Duration::new(now.seconds.cast_unsigned(), now.nanoseconds);
        assert!((before..=guest.now()).contains(&now));
        let random = operator.call(&probe, Random { length: 16 }).await;
        assert_matches!(random, Ok(bytes) if bytes.len() == 16);
        assert_eq!(operator.call(&probe, Arguments).await, Ok(Vec::new()));
    });
}

#[test]
fn a_component_reads_its_settings_and_the_kernels() {
    each_seed(async || {
        let (sim, probe) = probed(
            locket(),
            GUEST,
            &probing("\n[settings]\ncolour = \"blue\"\n"),
        )
        .await;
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
        let settings = settings.expect("an answer").expect("the settings");
        let mut read = BTreeMap::from_iter(settings);
        let state = read.remove("state").expect("its directory");
        assert!(state.ends_with("/guest/state/probe"), "{state}");
        assert_eq!(read, BTreeMap::from(kernels));
    });
}

#[test]
fn an_instance_is_bounded_by_its_memory() {
    each_seed(async || {
        let (sim, probe) = probed(
            locket(),
            GUEST,
            &probing("").replace("64 MiB", &format!("{} MiB", MEMORY >> 20)),
        )
        .await;
        let operator = sim.operator();
        assert_eq!(
            operator.call(&probe, Allocate { size: ALLOCATED }).await,
            Ok(())
        );
        let past = operator.call(&probe, Allocate { size: MEMORY }).await;
        assert_matches!(past, Err(schema::Error::Retry(_)));
        let state = sim.state(&probe, |state| *state != State::Running).await;
        assert_matches!(state, State::Restarting(Ended::Trap(_)));
    });
}

/// Starts the canonical locket with the app `run` on `guest`, from the flake `github:test/run`,
/// with `github:test/run-again` also declared. Each flake is the guest `run` connected for its
/// directory.
async fn running() -> Sim {
    Sim::builder(with_apps(locket(), &[("run", GUEST)]))
        .app("github:test/run", "run", PLAIN)
        .app("github:test/run-again", "run", PLAIN)
        .start()
        .await
}

/// Returns the contents of the file `runs` in the directory of `run` on `guest`, which has one
/// line for each run of the guest `run`.
fn runs(sim: &Sim) -> Option<Vec<u8>> {
    sim.host(&GUEST).state(RUN).remove(Path::new("runs"))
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
fn a_run_component_runs_again_when_its_instance_changes() {
    each_seed(async || {
        let sim = running().await;
        sim.until(async || runs(&sim)).await;
        sim.lock("run", "github:test/run-again");
        sim.deploy().await;
        let again = sim.until(async || runs(&sim).filter(|runs| runs != b"run\n"));
        assert_eq!(again.await, b"run\nrun\n");
    });
}

#[test]
fn an_app_of_wasi_alone_runs_unchanged() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let request = http::Request::get("https://example.org/").body(bytes::Bytes::new());
        let response = sim.https(request.expect("a request")).await;
        assert_eq!(response.status(), http::StatusCode::OK);
    });
}
