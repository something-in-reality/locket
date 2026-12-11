//! A component and its world: what it imports is linked within the world the declaration states,
//! `wasi:cli/run` is called as its instance starts, and an app of WASI alone runs unchanged.

use std::assert_matches;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use locket_test::{LOCKET, Sim};
use schema::certificate::{Certificate, Key};
use schema::declaration::{Grants, Mode, Setting};
use schema::kernel::{Ended, State};
use schema::test::{CLOUD, GUEST};
use schema::{Name, Placement};

/// The directory the guest `run` appends a line to at each run, as `kernel/guests/run` states.
const DATA: &str = "/data";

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
    let grants = Grants {
        filesystem: BTreeMap::from([(DATA.to_owned(), Mode::Write)]),
        ..Grants::default()
    };
    let placed = sim
        .place("run", "run", &[GUEST], grants, BTreeMap::new())
        .await;
    let unlisted = Name::from_static("unlisted");
    sim.declare(|declaration| {
        let mut component = declaration
            .components
            .remove(&placed.component)
            .expect("placed");
        component.world.imports.clear();
        declaration.components.insert(unlisted.clone(), component);
    })
    .await;
    let placement = Placement {
        component: unlisted,
        host: GUEST,
    };
    let state = sim.state(&placement, |state| matches!(state, State::Restarting(_)));
    assert_matches!(state.await, State::Restarting(Ended::Link(_)));
}

#[tokio::test(start_paused = true)]
async fn run_is_called_once_the_instance_starts() {
    let sim = started().await;
    let grants = Grants {
        filesystem: BTreeMap::from([(DATA.to_owned(), Mode::Write)]),
        ..Grants::default()
    };
    sim.place("run", "run", &[GUEST], grants, BTreeMap::new())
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
        .place("run", "run", &[GUEST], grants, BTreeMap::new())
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
    let key = Key {
        host: CLOUD,
        name: "example.org".to_owned(),
    };
    sim.until(async || sim.newest::<Certificate>(&key).await?.chain)
        .await;
    let request = http::Request::get("https://example.org/").body(bytes::Bytes::new());
    let response = sim.https(request.expect("a request")).await;
    assert_eq!(response.status(), http::StatusCode::OK);
}
