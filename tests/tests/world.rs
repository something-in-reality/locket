//! A component and its world: what it imports is linked within the world the declaration states,
//! what every component has needs no grant, its instance is bounded by its memory,
//! `wasi:cli/run` is called as its instance starts, and an app of WASI alone runs unchanged.

use std::assert_matches;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use identity::{Credential, Names};
use locket_test::guests::test::probe::probe::{Allocate, Arguments, Now, Random, Settings};
use locket_test::{LOCKET, Sim};
use schema::Placement;
use schema::declaration::{Component, Grants, Mode, Setting, World};
use schema::kernel::{Ended, State};
use schema::test::GUEST;

/// The directory the guest `run` appends a line to at each run, as `kernel/guests/run` states.
const DATA: &str = "/data";

/// The memory a test bounds the probe's instance by: room for the instance and for [`HELD`], not
/// for twice it.
const MEMORY: u64 = 16 << 20;

/// The memory a test has the probe hold within [`MEMORY`].
const HELD: u64 = 4 << 20;

/// Starts the canonical locket whose release is the edge's proxy.
async fn started() -> Sim {
    Sim::builder(LOCKET)
        .release(&["reverse-proxy"])
        .start()
        .await
}

#[tokio::test(start_paused = true)]
async fn an_import_the_world_does_not_list_fails_the_link() {
    let sim = started().await;
    let probe = sim.guest("probe", &[GUEST]);
    let world = World {
        imports: Vec::new(),
        ..probe.world.clone()
    };
    let placed = sim.place("probe", Component { world, ..probe }).await;
    let state = sim.state(&placed, |_| true).await;
    assert_matches!(state, State::Restarting(Ended::Link(_)));
}

#[tokio::test(start_paused = true)]
async fn clocks_random_and_cli_need_no_grant() {
    let sim = started().await;
    let probe = sim.place("probe", sim.guest("probe", &[GUEST])).await;
    let before = sim.now();
    let now = sim.call(&probe, Now).await.expect("the time");
    let now = Duration::new(now.seconds.cast_unsigned(), now.nanoseconds);
    assert!((before..=sim.now()).contains(&now));
    let random = sim.call(&probe, Random { length: 16 }).await;
    assert_matches!(random, Ok(bytes) if bytes.len() == 16);
    assert_eq!(sim.call(&probe, Arguments).await, Ok(Vec::new()));
}

#[tokio::test(start_paused = true)]
async fn a_component_reads_its_settings_and_the_kernels() {
    let sim = started().await;
    let settings = BTreeMap::from([("colour".to_owned(), Setting::Value("blue".to_owned()))]);
    let probe = Component {
        settings,
        ..sim.guest("probe", &[GUEST])
    };
    let keyless = sim.place("keyless", probe.clone()).await;
    let grants = Grants {
        key: true,
        ..Grants::default()
    };
    let keyed = sim.place("keyed", Component { grants, ..probe }).await;
    let root = schema::test::root(sim.seed());
    let names = Names {
        locket: schema::test::LOCKET,
        host: GUEST,
    };
    let credential = Credential::new(&root, names, None);
    let id = root.child(&schema::test::LOCKET).id().to_string();
    let kernels = [
        ("colour", "blue"),
        ("host", "guest"),
        ("locket", "test"),
        ("locket-id", &id),
    ];
    let kernels = kernels.map(|(name, value)| (name.to_owned(), value.to_owned()));
    let read = async |placement: &Placement| {
        let settings = sim.call(placement, Settings).await;
        settings.map(|settings| settings.map(BTreeMap::from_iter))
    };
    assert_eq!(
        read(&keyless).await,
        Ok(Ok(BTreeMap::from(kernels.clone())))
    );
    let key = credential
        .seed()
        .component(&keyed.component)
        .to_hex()
        .to_string();
    let mut with_key = BTreeMap::from(kernels);
    with_key.insert("key".to_owned(), key);
    assert_eq!(read(&keyed).await, Ok(Ok(with_key)));
}

#[tokio::test(start_paused = true)]
async fn an_instance_is_bounded_by_its_memory() {
    let sim = started().await;
    let probe = Component {
        memory: MEMORY,
        ..sim.guest("probe", &[GUEST])
    };
    let probe = sim.place("probe", probe).await;
    assert_eq!(sim.call(&probe, Allocate { size: HELD }).await, Ok(()));
    let past = sim.call(&probe, Allocate { size: MEMORY }).await;
    assert_matches!(past, Err(schema::Error::Retry(_)));
    let state = sim.state(&probe, |state| *state != State::Running).await;
    assert_matches!(state, State::Restarting(Ended::Trap(_)));
}

#[tokio::test(start_paused = true)]
async fn run_is_called_once_the_instance_starts() {
    let sim = started().await;
    let grants = Grants {
        filesystem: BTreeMap::from([(DATA.to_owned(), Mode::Write)]),
        ..Grants::default()
    };
    sim.place(
        "run",
        Component {
            grants,
            ..sim.guest("run", &[GUEST])
        },
    )
    .await;
    let runs = async || sim.files(&GUEST, DATA).remove(Path::new("runs"));
    sim.until(runs).await;
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(runs().await.as_deref(), Some(&b"run\n"[..]));
}

#[tokio::test(start_paused = true)]
async fn a_run_component_runs_again_when_its_statement_changes() {
    let sim = started().await;
    let grants = Grants {
        filesystem: BTreeMap::from([(DATA.to_owned(), Mode::Write)]),
        ..Grants::default()
    };
    let placed = sim
        .place(
            "run",
            Component {
                grants,
                ..sim.guest("run", &[GUEST])
            },
        )
        .await;
    let runs = async || sim.files(&GUEST, DATA).remove(Path::new("runs"));
    sim.until(runs).await;
    sim.declare(|declaration| {
        let component = declaration
            .components
            .get_mut(&placed.component)
            .expect("placed");
        let changed = Setting::Value("yes".to_owned());
        component.settings.insert("changed".to_owned(), changed);
    })
    .await;
    let again = sim.until(async || runs().await.filter(|runs| runs != b"run\n"));
    assert_eq!(again.await, b"run\nrun\n");
}

#[tokio::test(start_paused = true)]
async fn an_app_of_wasi_alone_runs_unchanged() {
    let sim = started().await;
    let request = http::Request::get("https://example.org/").body(bytes::Bytes::new());
    let response = sim.https(request.expect("a request")).await;
    assert_eq!(response.status(), http::StatusCode::OK);
}
