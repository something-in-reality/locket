//! The declaration applied: a newer one replaces a component whose statement changed and stops
//! one it drops; a component named by a derivation starts once its build is published.

use std::collections::BTreeMap;

use kernel::test::Locket;
use locket::declaration::{Platform, Setting, Source};
use locket::kernel::State;
use locket::nix::{self, Derivation, Run};
use locket::{Blob, Client as _, Error, Hash, Principal};
use tests::{eventually, locket, on, publish, read, retried, runs, start, state, wasm};

/// The setting `greeter` is given.
const GREETING: &str = "greeting";

/// Returns the setting `greeter` on `one` answers with.
async fn greeting(locket: &Locket) -> Option<String> {
    let request = echo::Request::Setting(GREETING.into());
    let sent = || locket.operator().send_to("greeter", Some("one"), &request);
    match retried("the greeting", sent).await {
        echo::Response::Setting(value) => value,
        other => panic!("a setting: {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn a_newer_declaration_replaces_a_changed_component_and_stops_a_dropped_one() {
    let builder = locket(6, &["one"])
        .component("greeter", wasm("echo"), on(&["one"]))
        .edit("greeter", |greeter| {
            let hello = Setting::Value("hello".into());
            greeter.settings.insert(GREETING.into(), hello);
        })
        .component("spare", wasm("echo"), on(&["one"]));
    let locket = start(builder).await;
    locket.running().await;
    assert_eq!(greeting(&locket).await.as_deref(), Some("hello"));

    let mut declaration = locket.declaration().clone();
    let greeter = declaration
        .components
        .get_mut("greeter")
        .expect("`greeter` is declared");
    greeter
        .settings
        .insert(GREETING.into(), Setting::Value("goodbye".into()));
    declaration.components.remove("spare");
    publish(&locket, &declaration).await;

    assert_eq!(greeting(&locket).await.as_deref(), Some("goodbye"));
    let one = locket.host("one");
    assert_eq!(state(one, "spare"), None);
    let request = echo::Request::Echo("hello".into());
    let sent = locket
        .operator()
        .send_to("spare", Some("one"), &request)
        .await;
    assert!(matches!(sent, Err(Error::Retry(_))), "{sent:?}");
    let status = one.status();
    let greeter = status
        .components
        .iter()
        .find(|component| component.name == "greeter");
    let hash = greeter.and_then(|greeter| greeter.hash);
    assert_eq!(hash, Some(Hash::of(&read("echo"))));
}

#[tokio::test(start_paused = true)]
async fn a_component_named_by_a_derivation_starts_once_its_build_is_published() {
    let path = "/nix/store/6p0hh2a1x9n4zj5c7q8r2m3b4v5w6y7k-echo.drv";
    let closure = b"the closure of the derivation";
    let derivation = Derivation {
        path: path.into(),
        platform: Platform::X86_64Linux,
        closure: Blob {
            hash: Hash::of(closure),
            size: closure.len() as u64,
            media_type: nix::EXPORT.into(),
        },
    };
    let builder = locket(6, &["one"])
        .component("echo", wasm("echo"), on(&["one"]))
        .edit("echo", move |component| {
            component.source = Source::Derivation(derivation)
        });
    let locket = start(builder).await;
    let one = locket.host("one");
    let waiting = || match state(one, "echo") {
        Some(State::Waiting(reason)) if reason.contains(path) => Some(()),
        _ => None,
    };
    eventually("`echo` waits for its build", waiting).await;

    let operator = locket.operator();
    let wasm = read("echo");
    let component = retried("the component's upload", || {
        locket::blob::add(operator, "application/wasm", &wasm)
    })
    .await;
    let built = Run {
        derivation: path.into(),
        state: nix::State::Built {
            outputs: BTreeMap::from([(
                "out".into(),
                "/nix/store/1b9fzn4s2c0d7m3k8p5q6r2v4w6x8y0h-echo".into(),
            )]),
            closure: component.clone(),
            nars: Vec::new(),
            component: Some(component.clone()),
        },
    };
    operator.publish(&built).await.expect("published");

    runs(one, "echo").await;
    let status = one.status();
    let listed = status
        .components
        .iter()
        .find(|listed| listed.name == "echo");
    assert_eq!(listed.and_then(|listed| listed.hash), Some(component.hash));
    let request = echo::Request::Echo("built".into());
    let answered = retried("an echo", || {
        operator.send_to("echo", Some("one"), &request)
    })
    .await;
    let expected = echo::Response::Echo {
        text: "built".into(),
        principal: Principal::Operator,
    };
    assert_eq!(answered, expected);
}
