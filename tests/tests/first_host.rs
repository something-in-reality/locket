//! The first host of a locket: handed its declaration by an operator, it fetches its components
//! from the operator's `blob`, runs `log` and `blob`, and then reads the declaration from its own
//! `log`.

use std::collections::BTreeMap;

use kernel::test::{Locket, MEMORY};
use locket::declaration::{Component, Declaration, Grants, Hosts, Line, Source};
use locket::kernel::{NAME, Request, Response};
use locket::log::{self, Expected};
use locket::{Blob, Event as _, Interface, Request as _};
use tests::{eventually, on, read, retried, runs, wasm};

/// Returns `log` or `blob` on `one`, its WebAssembly `wasm` and its world `world`, with its state.
fn on_one(wasm: Blob, world: Vec<Line>) -> Component {
    Component {
        source: Source::Blob(wasm),
        world,
        hosts: on(&["one"]),
        names: Vec::new(),
        access: Vec::new(),
        settings: BTreeMap::new(),
        grants: Grants {
            state: true,
            ..Grants::default()
        },
        memory: MEMORY,
    }
}

#[tokio::test(start_paused = true)]
async fn a_first_host_fetches_its_components_from_its_operator_and_reads_its_own_log() {
    let locket = Locket::builder()
        .seed(11)
        .host("one")
        .component("blob", wasm("blob"), Hosts::Operator)
        .edit("blob", |blob| blob.grants.state = true)
        .build()
        .await;
    locket.running().await;
    let operator = locket.operator();
    let upload = |name: &'static str| {
        let wasm = read(name);
        async move {
            retried("an upload", || {
                locket::blob::add(operator, "application/wasm", &wasm)
            })
            .await
        }
    };
    let (log_wasm, blob_wasm) = (upload("log").await, upload("blob").await);

    let mut declaration: Declaration = locket.declaration().clone();
    let log_world = vec![
        Line {
            package: locket::pin::Request::PACKAGE.into(),
            interface: Interface::Client,
        },
        Line {
            package: log::Request::PACKAGE.into(),
            interface: Interface::Handler,
        },
    ];
    let blob_world = declaration.components["blob"].world.clone();
    declaration.components = BTreeMap::from([
        ("log".to_owned(), on_one(log_wasm.clone(), log_world)),
        ("blob".to_owned(), on_one(blob_wasm.clone(), blob_world)),
    ]);
    let declare = Request::Declare(Box::new(declaration.clone()));
    let declared = operator.send_to(NAME, Some("one"), &declare).await;
    assert_eq!(declared, Ok(Response::Declared));

    let one = locket.host("one");
    runs(one, "log").await;
    runs(one, "blob").await;
    let cached = locket.directories("one").cache.join("components");
    for fetched in [&log_wasm, &blob_wasm] {
        let path = cached.join(format!("{}.wasm", fetched.hash));
        assert!(path.exists(), "`{}` is cached", path.display());
    }
    assert_eq!(one.status().declaration, None);

    let append = log::Request::Append {
        topic: Declaration::TOPIC.into(),
        key: locket::encode(&()),
        value: Some(locket::encode(&declaration)),
        blobs: declaration.blobs(),
        expected: Expected::Absent,
    };
    let appended = retried("the declaration's append", || {
        operator.send_to("log", Some("one"), &append)
    })
    .await;
    let log::Response::Appended(offset) = appended else {
        panic!("an append: {appended:?}");
    };
    let applied = || (one.status().declaration == Some(offset)).then_some(());
    eventually("`one` reads the declaration from its log", applied).await;
    assert_eq!(one.declaration().as_deref(), Some(&declaration));
}
