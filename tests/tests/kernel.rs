//! The kernel on the simulated locket, each test named as the rule it states.
//!
//! The guests are built first, by `kernel/guests/build`, and read from
//! `kernel/guests/target/wasm32-wasip3/release`. `site` imports `verify:prover/prover`, which
//! `prover` exports; `run`, `settings` and `bind` export `wasi:cli/run`. Each is an app on `guest`
//! (and `prover` on `cloud` where a test needs two kernels), whose world and `component.toml`
//! are the directory a test makes of it.

use std::assert_matches;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kernel::Message;
use locket_test::{LOCKET, QUIET, Sim};
use schema::certificate::{self, Certificate};
use schema::declaration::{Component, Declaration, Setting, Signed, World};
use schema::kernel::{Declare, Diagnostic, State, Status};
use schema::native::{KERNEL, Request};
use schema::test::{CLOUD, GUEST, HOSTNAME, LAPTOP, SITE};
use schema::{Error, Name, Placement, Principal, Schema};
use serde::{Deserialize, Serialize};
use wit_parser::WorldItem;
use wit_parser::decoding::{DecodedWasm, decode};

/// The interface the site imports and the prover exports.
const PROVER_INTERFACE: &str = "verify:prover/prover@1.0.0";

/// The prover's name.
const PROVER: Name = Name::from_static("prover");

/// The bytes that flow each way in the streaming tests.
const FIVE_MIB: u64 = 5 << 20;

/// A size no test reaches before it cuts the connection.
const ENDLESS: u64 = 1 << 50;

/// The bytes that flow before a test cuts the connection.
const BEFORE_CUT: u64 = 1 << 20;

/// The port the bind guest binds.
const BOUND: u16 = 47391;

/// The three hosts of the canonical locket.
macro_rules! hosts {
    () => {
        r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object", "edge"]
modules = ["base"]
users = []
"#
    };
}

/// The site and the prover, both on `guest`.
const TOGETHER: &str = concat!(
    hosts!(),
    r#"
[apps.site]
source = "github:test/site"
hosts = ["guest"]
hostnames = []

[apps.prover]
source = "github:test/prover"
hosts = ["guest"]
hostnames = []
"#
);

/// The site on `guest` and the prover on `cloud`.
const APART: &str = concat!(
    hosts!(),
    r#"
[apps.site]
source = "github:test/site"
hosts = ["guest"]
hostnames = []

[apps.prover]
source = "github:test/prover"
hosts = ["cloud"]
hostnames = []
"#
);

/// The canonical locket's app, a handler of `example.org`, on `guest` in place of `cloud`.
const SERVED_APART: &str = concat!(
    hosts!(),
    r#"
[apps.site]
source = "github:example/site"
hosts = ["guest"]
hostnames = ["example.org"]
"#
);

/// A guest that writes a line to `/data/runs` each time it runs.
const RUN: &str = concat!(
    hosts!(),
    r#"
[apps.run]
source = "github:test/run"
hosts = ["guest"]
hostnames = []
"#
);

/// A guest that writes the setting `locket-id` to `/data/locket-id`.
const SETTINGS: &str = concat!(
    hosts!(),
    r#"
[apps.settings]
source = "github:test/settings"
hosts = ["guest"]
hostnames = []
"#
);

/// A guest that binds a port on loopback and on any address.
const BIND: &str = concat!(
    hosts!(),
    r#"
[apps.bind]
source = "github:test/bind"
hosts = ["guest"]
hostnames = []
"#
);

/// The world of a guest that exports `wasi:cli/run` alone.
const RUNNING: &str =
    "package local:running;\n\nworld running {\n    export wasi:cli/run@0.3.2;\n}\n";

/// The `component.toml` that bounds a guest's memory.
const BOUNDED: &str = "memory = \"4 MiB\"\n";

/// The `component.toml` that lets a guest write `/data`.
const DATA: &str = "memory = \"64 MiB\"\n\n[grants]\nfilesystem = { \"/data\" = \"write\" }\n";

/// `verify:prover/prover`'s `workload`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
struct Workload {
    name: String,
    steps: u32,
    tags: Vec<String>,
    seed: Option<u64>,
}

/// `verify:prover/prover`'s `proof`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
struct Proof {
    digest: Vec<u8>,
    took: u64,
}

/// `link:site/run`'s `tally`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
struct Tally {
    proof: Proof,
    sent: u64,
    received: u64,
    intact: bool,
    ended: Result<(), Error>,
}

/// `link:site/run`'s `check`: whether a proof is one.
#[derive(Debug, Serialize, Deserialize, Schema)]
struct Check(Proof);

impl Request for Check {
    const INTERFACE: &'static str = "link:site/run";
    const FUNCTION: &'static str = "check";
    type Response = bool;
}

/// `link:site/run`'s `prove`: a workload proved by the prover, over a transcript of a size.
#[derive(Debug, Serialize, Deserialize, Schema)]
struct Prove(Workload, u64);

impl Request for Prove {
    const INTERFACE: &'static str = "link:site/run";
    const FUNCTION: &'static str = "prove";
    type Response = Tally;
}

/// `link:site/run`'s `count`: the bytes of the stream the request carries.
#[derive(Debug, Serialize, Deserialize, Schema)]
struct Count(());

impl Request for Count {
    const INTERFACE: &'static str = "link:site/run";
    const FUNCTION: &'static str = "count";
    type Response = u64;
}

/// `verify:prover/prover`'s `check`.
#[derive(Debug, Serialize, Deserialize, Schema)]
struct ProverCheck(Proof);

impl Request for ProverCheck {
    const INTERFACE: &'static str = PROVER_INTERFACE;
    const FUNCTION: &'static str = "check";
    type Response = bool;
}

/// Returns the directory of the workspace.
fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// Returns the build of the guest `name`.
fn guest(name: &str) -> PathBuf {
    let built = workspace().join("kernel/guests/target/wasm32-wasip3/release");
    built.join(format!("guest_{name}.wasm"))
}

/// Returns a directory that holds `world` as `world.wit`, the workspace's directory `deps` as
/// `deps/`, and `component` as `component.toml`.
fn source(world: &str, deps: &str, component: &str) -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("a directory");
    std::fs::write(directory.path().join("world.wit"), world).expect("the world is written");
    let deps = workspace().join(deps);
    std::os::unix::fs::symlink(deps, directory.path().join("deps")).expect("deps are linked");
    std::fs::write(directory.path().join("component.toml"), component)
        .expect("component.toml is written");
    directory
}

/// Starts `locket`, which places the site and the prover, each bounded to 4 MiB, and waits until
/// each host runs what it places; on iroh where `iroh`. The sources stay while they are held.
async fn linked(locket: &str, iroh: bool) -> (Sim, [tempfile::TempDir; 2]) {
    let site = include_str!("../../kernel/guests/site/wit/world.wit");
    let prover = include_str!("../../kernel/guests/prover/wit/world.wit");
    let sources = [
        source(site, "kernel/guests/wit", BOUNDED),
        source(prover, "kernel/guests/wit", BOUNDED),
    ];
    let builder = Sim::builder(locket).release(&[]);
    let builder = builder.app("github:test/site", sources[0].path(), guest("site"));
    let builder = builder.app("github:test/prover", sources[1].path(), guest("prover"));
    let sim = if iroh { builder.iroh() } else { builder }.start().await;
    sim.settled().await;
    (sim, sources)
}

/// Returns the interfaces the build `wasm` imports that hold a function, but those of
/// `wasi:cli`, `wasi:clocks` and `wasi:random`, which the kernel serves to every component.
fn imported(wasm: &Path) -> Vec<String> {
    let wasm = std::fs::read(wasm).expect("the guest is built");
    let DecodedWasm::Component(resolve, world) = decode(&wasm).expect("a component") else {
        panic!("the guest is no component");
    };
    let served = ["wasi:cli/", "wasi:clocks/", "wasi:random/"];
    let imports = resolve.worlds[world].imports.iter();
    let named = imports.filter_map(|(key, item)| match item {
        WorldItem::Interface { id, .. } if !resolve.interfaces[*id].functions.is_empty() => {
            Some(resolve.name_world_key(key))
        }
        _ => None,
    });
    named
        .filter(|name| !served.iter().any(|package| name.starts_with(package)))
        .collect()
}

/// Starts `locket`, which places the app `reference` on `guest`: the guest `name`, whose world
/// is `world` and whose `component.toml` is `component`; and states each interface its build
/// imports as its world's.
async fn running(
    locket: &str,
    reference: &str,
    name: &str,
    world: &str,
    component: &str,
) -> (Sim, tempfile::TempDir) {
    let source = source(world, "locket/wit/deps", component);
    let sim = Sim::builder(locket)
        .seed(0)
        .release(&[])
        .app(reference, source.path(), guest(name))
        .start()
        .await;
    let data = sim.root(&GUEST).join("data");
    std::fs::create_dir_all(data).expect("the directory is made");
    let imports = imported(&guest(name));
    sim.declare(|declaration| {
        let app = declaration.components.get_mut(name);
        let app = app.expect("the app is declared");
        app.world.imports.extend(imports);
    })
    .await;
    (sim, source)
}

/// Asks the site, as the operator, on `guest`.
async fn ask<R: Request>(sim: &Sim, request: impl Into<Message<R>>) -> schema::Result<R::Response> {
    let response = sim.request(&SITE, Some(&GUEST), request).await;
    response.map(|response| response.value)
}

/// Returns a workload whose every field holds a value.
fn workload(tags: &[&str]) -> Workload {
    Workload {
        name: "fold".into(),
        steps: 7,
        tags: tags.iter().map(|&tag| tag.to_owned()).collect(),
        seed: Some(0x0102_0304_0506_0708),
    }
}

/// Returns the digest the prover makes of `workload`.
fn digest(workload: &Workload) -> Vec<u8> {
    let mut digest = workload.name.as_bytes().to_vec();
    for tag in &workload.tags {
        digest.extend_from_slice(tag.as_bytes());
    }
    digest.extend(workload.seed.iter().flat_map(|seed| seed.to_le_bytes()));
    digest
}

/// Returns a proof of `digest`.
fn proof(digest: &[u8]) -> Proof {
    Proof {
        digest: digest.to_vec(),
        took: 3,
    }
}

/// Returns the lines of the file `path`; none where it does not read.
fn lines(path: &Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |read| read.lines().count())
}

#[tokio::test(start_paused = true)]
async fn a_request_s_values_cross_as_its_function_types_them_on_one_host_and_across_two_kernels() {
    for locket in [TOGETHER, APART] {
        let (sim, _sources) = linked(locket, false).await;
        assert_eq!(ask(&sim, Check(proof(b"x"))).await, Ok(true));
        let workload = workload(&["a", "bc"]);
        let tally = ask(&sim, Prove(workload.clone(), 1024)).await;
        let expected = Tally {
            proof: Proof {
                digest: digest(&workload),
                took: 7,
            },
            sent: 1024,
            received: 1024,
            intact: true,
            ended: Ok(()),
        };
        assert_eq!(tally, Ok(expected));
    }
}

#[tokio::test(start_paused = true)]
async fn streams_of_5_mib_flow_both_ways_at_once_each_guest_bounded_to_4_mib() {
    for locket in [TOGETHER, APART] {
        let (sim, _sources) = linked(locket, false).await;
        let tally = ask(&sim, Prove(workload(&[]), FIVE_MIB)).await;
        let tally = tally.expect("the prover proves");
        assert_eq!((tally.sent, tally.received), (FIVE_MIB, FIVE_MIB));
        assert!(
            tally.intact,
            "the transcript is the input, each byte plus one"
        );
        assert_eq!(tally.ended, Ok(()));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_and_streams_are_carried_between_two_kernels_on_iroh() {
    let (sim, _sources) = linked(APART, true).await;
    let tally = ask(&sim, Prove(workload(&[]), FIVE_MIB)).await;
    let tally = tally.expect("the prover proves");
    assert_eq!((tally.sent, tally.received), (FIVE_MIB, FIVE_MIB));
    assert!(tally.intact);
    assert_eq!(tally.ended, Ok(()));
    assert_eq!(ask(&sim, Check(proof(b"x"))).await, Ok(true));
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_ends_clean_resolves_its_future_ok_in_the_receiving_guest() {
    for locket in [TOGETHER, APART] {
        let (sim, _sources) = linked(locket, false).await;
        let tally = ask(&sim, Prove(workload(&[]), 1024)).await;
        let tally = tally.expect("the prover proves");
        assert_eq!((tally.received, tally.ended), (1024, Ok(())));
    }
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_ends_with_reject_resolves_its_future_err_reject_in_the_receiving_guest() {
    for locket in [TOGETHER, APART] {
        let (sim, _sources) = linked(locket, false).await;
        let tally = ask(&sim, Prove(workload(&["reject-input"]), 1024)).await;
        let tally = tally.expect("the prover proves");
        assert_eq!(tally.received, 1024);
        assert_matches!(tally.ended, Err(Error::Reject(_)));
    }
}

#[tokio::test(start_paused = true)]
async fn a_stream_dropped_with_reject_is_seen_as_reject_by_the_callers_guest() {
    for locket in [TOGETHER, APART] {
        let (sim, _sources) = linked(locket, false).await;
        let tally = ask(&sim, Prove(workload(&["reject"]), 1024)).await;
        let tally = tally.expect("the prover answers");
        assert_eq!(tally.received, 0);
        assert_matches!(tally.ended, Err(Error::Reject(_)));
    }
}

#[tokio::test(start_paused = true)]
async fn a_connection_cut_before_the_answer_answers_the_request_retry() {
    let (sim, _sources) = linked(APART, false).await;
    let stalled = ask(&sim, Prove(workload(&["stall"]), ENDLESS));
    let cut = async {
        sim.network().carried(BEFORE_CUT, 0).await;
        sim.partition(&GUEST, &CLOUD);
    };
    let (stalled, ()) = tokio::join!(stalled, cut);
    assert_matches!(stalled, Err(Error::Retry(_)));
}

#[tokio::test(start_paused = true)]
async fn a_connection_cut_after_the_answer_ends_each_stream_short_and_its_future_err_retry() {
    let (sim, _sources) = linked(APART, false).await;
    let proving = ask(&sim, Prove(workload(&[]), ENDLESS));
    let cut = async {
        sim.network().carried(0, BEFORE_CUT).await;
        sim.partition(&GUEST, &CLOUD);
    };
    let (tally, ()) = tokio::join!(proving, cut);
    let tally = tally.expect("the prover answered before the cut");
    assert!(tally.sent < ENDLESS && tally.received >= BEFORE_CUT);
    assert!(tally.intact);
    assert_matches!(tally.ended, Err(Error::Retry(_)));
}

#[tokio::test(start_paused = true)]
async fn a_bare_stream_is_carried_and_ends_as_its_pipe_ends() {
    let (sim, _sources) = linked(TOGETHER, false).await;
    let chunk = || Ok(bytes::Bytes::from_static(&[1; 1000]));
    for end in [Ok(()), Err(Error::Retry("cut".into()))] {
        let chunks = [chunk(), chunk(), chunk()]
            .into_iter()
            .chain(end.err().map(Err));
        let request = Message {
            value: Count(()),
            streams: vec![Box::pin(futures::stream::iter(chunks))],
        };
        assert_eq!(ask::<Count>(&sim, request).await, Ok(3000));
    }
}

#[tokio::test(start_paused = true)]
async fn a_trapped_instance_is_restarted_and_its_requests_in_flight_are_answered_retry() {
    let (sim, _sources) = linked(TOGETHER, false).await;
    let trapped = ask(&sim, Check(proof(b""))).await;
    assert_matches!(trapped, Err(Error::Retry(_)));
    let restarted = sim
        .until(async || ask(&sim, Check(proof(b"x"))).await.ok())
        .await;
    assert!(restarted);
}

#[tokio::test(start_paused = true)]
async fn a_component_reaches_nothing_its_world_does_not_import() {
    let (sim, _sources) = linked(TOGETHER, false).await;
    let bare = Name::from_static("bare");
    sim.declare(|declaration| {
        let site = declaration.components[&SITE].clone();
        let imports = site.world.imports.iter();
        let imports = imports.filter(|import| *import != PROVER_INTERFACE);
        let world = World {
            imports: imports.cloned().collect(),
            exports: site.world.exports.clone(),
        };
        declaration
            .components
            .insert(bare.clone(), Component { world, ..site });
    })
    .await;
    sim.until(async || {
        let status = sim.kernel(&GUEST).status();
        matches!(status.components.get(&bare), Some(State::Restarting(_))).then_some(())
    })
    .await;
    let checked = sim
        .request::<Check>(&bare, Some(&GUEST), Check(proof(b"x")))
        .await;
    assert_matches!(checked, Err(Error::Retry(_)));
}

#[tokio::test(start_paused = true)]
async fn a_request_from_a_host_the_declaration_does_not_place_the_sender_on_is_refused() {
    let (sim, _sources) = linked(APART, false).await;
    let from = |host: Name| Placement {
        component: SITE,
        host,
    };
    let check = || ProverCheck(proof(b"x"));
    let placed = sim
        .request_as(&from(GUEST), &PROVER, Some(&CLOUD), check())
        .await;
    assert_eq!(placed.map(|response| response.value), Ok(true));
    let unplaced = sim
        .request_as(&from(LAPTOP), &PROVER, Some(&CLOUD), check())
        .await;
    assert_matches!(unplaced, Err(Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn a_request_for_a_hostname_reaches_the_component_that_serves_it_on_another_host() {
    let sim = Sim::builder(SERVED_APART)
        .release(&["reverse-proxy"])
        .start()
        .await;
    let key = certificate::Key {
        host: CLOUD,
        name: HOSTNAME.to_owned(),
    };
    sim.until(async || sim.newest::<Certificate>(&key).await?.chain)
        .await;
    let request = http::Request::get("https://example.org/notes?page=2").body(bytes::Bytes::new());
    let response = sim.https(request.expect("a request")).await;
    assert_eq!(response.status(), http::StatusCode::OK);
    assert_eq!(&response.body()[..], b"/notes?page=2");
}

#[tokio::test(start_paused = true)]
async fn the_identical_declaration_handed_again_changes_nothing() {
    let sim = Sim::builder(LOCKET).release(&[]).start().await;
    let guest = sim.kernel(&GUEST);
    let held = sim.until(async || guest.declaration()).await;
    assert_eq!(guest.declare(sim.sign(&sim.declaration())), Ok(()));
    let after = guest
        .declaration()
        .expect("the host applies the declaration");
    assert!(
        Arc::ptr_eq(&held, &after),
        "the declaration is applied once"
    );
}

#[tokio::test(start_paused = true)]
async fn a_declaration_signed_by_another_key_is_refused() {
    let sim = Sim::builder(LOCKET).release(&[]).start().await;
    let newer = Declaration {
        serial: sim.declaration().serial + 1,
        ..sim.declaration()
    };
    let refused = sim.kernel(&GUEST).declare(sim.forge(&newer));
    assert_matches!(refused, Err(Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn a_declaration_of_a_lower_serial_than_the_held_is_refused() {
    let sim = Sim::builder(LOCKET).release(&[]).start().await;
    let first = sim.declaration();
    sim.declare(|_| {}).await;
    sim.settled().await;
    let older = sim.kernel(&GUEST).declare(sim.sign(&first));
    assert_matches!(older, Err(Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn an_undeclared_host_applies_the_declaration_a_peer_hands_it() {
    let sim = Sim::builder(LOCKET).release(&[]).undeclared().start().await;
    let signed = sim.sign(&schema::test::declaration());
    assert_eq!(sim.kernel(&GUEST).status().serial, None);
    assert_eq!(sim.kernel(&LAPTOP).declare(signed.clone()), Ok(()));
    let kernel = Name::from_static(KERNEL);
    let peer = Placement {
        component: kernel.clone(),
        host: LAPTOP,
    };
    let handed = sim
        .request_as(&peer, &kernel, Some(&GUEST), Declare { signed })
        .await;
    assert_matches!(handed, Ok(_));
    assert_eq!(sim.kernel(&GUEST).status().serial, Some(1));
}

#[tokio::test(start_paused = true)]
async fn a_newer_signed_declaration_published_on_its_topic_is_applied() {
    let sim = Sim::builder(LOCKET).release(&[]).start().await;
    sim.settled().await;
    sim.stop(&GUEST).await;
    sim.declare(|_| {}).await;
    sim.start(&GUEST).await;
    sim.until(async || (sim.kernel(&GUEST).status().serial == Some(2)).then_some(()))
        .await;
}

#[tokio::test(start_paused = true)]
async fn status_is_published_when_what_the_host_runs_changes() {
    let sim = Sim::builder(LOCKET).release(&[]).start().await;
    let published = async |serial: u64| {
        let status = sim.newest::<Status>(&GUEST).await?;
        (status.serial == Some(serial)).then_some(())
    };
    sim.until(async || published(1).await).await;
    sim.declare(|_| {}).await;
    sim.until(async || published(2).await).await;
}

#[tokio::test(start_paused = true)]
async fn a_host_rebooted_publishes_once_its_components_run_again_a_status_that_shows_them_running()
{
    let sim = Sim::builder(LOCKET).release(&[]).start().await;
    sim.settled().await;
    let (cloud, guest) = (CLOUD, GUEST);
    tokio::join!(sim.reboot(&cloud), sim.reboot(&guest));
    sim.settled().await;
    for host in [CLOUD, GUEST] {
        let running = sim.kernel(&host).status();
        assert!(
            running
                .components
                .values()
                .all(|state| *state == State::Running)
        );
        sim.until(async || (sim.newest::<Status>(&host).await? == running).then_some(()))
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_guest_s_standard_error_is_published_as_a_diagnostic() {
    let (sim, _sources) = linked(TOGETHER, false).await;
    let trapped = ask(&sim, Check(proof(b""))).await;
    assert_matches!(trapped, Err(Error::Retry(_)));
    sim.until(async || {
        let diagnostics = sim.events::<Diagnostic>().await;
        let mut diagnostics = diagnostics.into_iter();
        diagnostics.find(|diagnostic| diagnostic.component == PROVER && diagnostic.host == GUEST)
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn an_event_the_operator_appends_is_stamped_operator() {
    let sim = Sim::builder(LOCKET).release(&[]).start().await;
    let log = sim.kernel(&CLOUD).log().clone();
    let newest = sim
        .until(async || log.topic::<Signed>().newest().await.ok().flatten())
        .await;
    assert_eq!(newest.author, Principal::Operator);
}

#[tokio::test(start_paused = true)]
async fn a_run_that_fails_is_restarted_and_one_that_returns_ok_is_not_until_it_changes() {
    let (sim, _source) = running(RUN, "github:test/run", "run", RUNNING, DATA).await;
    let data = sim.root(&GUEST).join("data");
    let runs = data.join("runs");
    sim.until(async || (lines(&runs) >= 1).then_some(())).await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(lines(&runs), 1, "a run that returns ok is not restarted");
    for exit in ["err", "trap"] {
        std::fs::write(data.join("exit"), exit).expect("the exit is written");
        let before = lines(&runs);
        sim.declare(|declaration| {
            let run = declaration.components.get_mut(&Name::from_static("run"));
            let run = run.expect("the declaration states `run`");
            run.settings
                .insert("exit".into(), Setting::Value(exit.into()));
        })
        .await;
        sim.until(async || (lines(&runs) >= before + 3).then_some(()))
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_component_reads_the_locket_s_id_as_a_setting() {
    let world = include_str!("../../kernel/guests/settings/world.wit");
    let (sim, _source) = running(SETTINGS, "github:test/settings", "settings", world, DATA).await;
    let written = sim.root(&GUEST).join("data/locket-id");
    let read = sim
        .until(async || std::fs::read_to_string(&written).ok())
        .await;
    let id: identity::Id<identity::Locket> = read.parse().expect("the setting is an id");
    assert_eq!(id, schema::test::root(0).child(&schema::test::LOCKET).id());
}

#[tokio::test(start_paused = true)]
async fn a_component_granted_a_loopback_port_is_refused_a_bind_of_it_on_another_address() {
    let component = format!("{DATA}sockets = {{ loopback = [{BOUND}] }}\n");
    let (sim, _source) = running(BIND, "github:test/bind", "bind", RUNNING, &component).await;
    let written = sim.root(&GUEST).join("data/bound");
    let bound = sim
        .until(async || std::fs::read_to_string(&written).ok())
        .await;
    assert_eq!(bound, "loopback bound\nany ErrorCode::AccessDenied\n");
}
