//! The plug's mechanics, on the built guests.
//!
//! The guests are read from `$PLUG_GUESTS`, by default this workspace's
//! `target/wasm32-wasip3/release`. Build them first:
//! `nix/cg build --manifest-path proofs/plug/Cargo.toml -p echo -p asker -p greedy --target wasm32-wasip3 --release`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use futures::future::join_all;
use host::plug::{Caller, Placement, Refusal};
use host::{Carried, Kernel, Unstated};
use locket::{event_hash, request_hash};
use types::{Asked, Asker, Echo, Echoed, Note, Seen};
use wasmtime::component::Component;

fn guests() -> PathBuf {
    std::env::var_os("PLUG_GUESTS").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/wasm32-wasip3/release"),
        PathBuf::from,
    )
}

fn guest(name: &str) -> Vec<u8> {
    let path = guests().join(format!("{name}.wasm"));
    std::fs::read(&path).unwrap_or_else(|error| panic!("`{}`: {error}; build the guests", path.display()))
}

fn world(name: &str) -> world::World {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("../guests/{name}/world.wit"));
    world::World::read(&path).unwrap()
}

fn encode<T: serde::Serialize>(value: &T) -> Vec<u8> {
    postcard::to_allocvec(value).unwrap()
}

/// Asks `asker` component `component` to relay `echo`, as an operator.
async fn relay(kernel: &Kernel, component: &str, echo: Echo) -> Result<Echoed, Refusal> {
    let reply = kernel.deliver(component, Caller::Operator, encode(&Asker::Relay(echo))).await?;
    match postcard::from_bytes(&reply).unwrap() {
        Asked::Relayed(echoed) => Ok(echoed),
        other => panic!("relayed {other:?}"),
    }
}

fn held(text: impl Into<String>, hold_ms: u32) -> Echo {
    Echo { text: text.into(), hold_ms }
}

// One instance of `echo` answers a hundred asks at once while its `run` runs, each naming the
// component that asked.
#[tokio::test(flavor = "multi_thread")]
async fn one_instance_answers_a_hundred_asks_at_once_while_it_runs() {
    let kernel = Kernel::new("one");
    let started = Instant::now();
    let echo = Component::new(kernel.engine(), guest("echo")).unwrap();
    let compiled = started.elapsed();
    let asker = Component::new(kernel.engine(), guest("asker")).unwrap();

    let started = Instant::now();
    kernel.start("echo", &echo).unwrap();
    kernel.start("asker-a", &asker).unwrap();
    kernel.start("asker-b", &asker).unwrap();
    let first = relay(&kernel, "asker-a", held("first", 0)).await.unwrap();
    let first_ask = started.elapsed();
    let started = Instant::now();
    let rounds = 100;
    for _ in 0..rounds {
        relay(&kernel, "asker-a", held("again", 0)).await.unwrap();
    }
    let ask = started.elapsed() / rounds;
    eprintln!("compile echo {compiled:?}; link, instantiate three and ask once {first_ask:?}; one ask through asker {ask:?}");
    assert_eq!(first.text, "first");

    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = Instant::now();
    let asks = (0..100).map(|i| {
        let component = if i % 2 == 0 { "asker-a" } else { "asker-b" };
        let kernel = kernel.clone();
        async move { (component, i, relay(&kernel, component, held(i.to_string(), 500)).await) }
    });
    let replies = join_all(asks).await;
    let elapsed = started.elapsed();
    eprintln!("a hundred asks held 500 ms each, at once: {elapsed:?}");
    let mut peak = 0;
    for (component, i, reply) in replies {
        let echoed = reply.unwrap();
        assert_eq!(echoed.text, i.to_string());
        let caller = Seen::Component { component: component.to_owned(), host: "one".to_owned() };
        assert_eq!(echoed.caller, caller);
        assert!(echoed.ticks > 0, "`run` woke");
        peak = peak.max(echoed.peak);
    }
    assert_eq!(peak, 100);
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    assert_eq!(kernel.instances("echo"), 1);
    let later = relay(&kernel, "asker-b", held("later", 0)).await.unwrap();
    assert!(later.ticks > first.ticks, "`run` still runs");
}

// A trap ends `echo`'s instance: each request in flight is refused `retry`, and a new instance
// answers the next.
#[tokio::test(flavor = "multi_thread")]
async fn a_trap_ends_the_instance_and_its_requests_in_flight_are_retried() {
    let kernel = Kernel::new("one");
    kernel.load("echo", &guest("echo")).unwrap();
    kernel.load("asker", &guest("asker")).unwrap();
    assert_eq!(relay(&kernel, "asker", held("before", 0)).await.unwrap().served, 1);

    let in_flight: Vec<_> = (0..10)
        .map(|i| {
            let kernel = kernel.clone();
            tokio::spawn(async move { relay(&kernel, "asker", held(i.to_string(), 5_000)).await })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    let trapped = relay(&kernel, "asker", held(Echo::TRAP, 0)).await;
    assert!(matches!(trapped, Err(Refusal::Retry(_))), "{trapped:?}");
    for asked in in_flight {
        let asked = asked.await.unwrap();
        assert!(matches!(asked, Err(Refusal::Retry(_))), "{asked:?}");
    }
    assert!(started.elapsed() < Duration::from_secs(2), "refused before their holds passed");

    let after = relay(&kernel, "asker", held("after", 0)).await.unwrap();
    assert_eq!(after.text, "after");
    assert_eq!(after.served, 1, "a new instance, with fresh memory");
    assert_eq!(kernel.instances("echo"), 2);
    assert_eq!(kernel.instances("asker"), 1);
}

// `publish` and `get` carry a typed event through the topic's table, its author the component.
#[tokio::test(flavor = "multi_thread")]
async fn publish_and_get_carry_a_typed_event() {
    let kernel = Kernel::new("one");
    kernel.load("echo", &guest("echo")).unwrap();
    kernel.load("asker", &guest("asker")).unwrap();
    let note = Note { name: "first".to_owned(), text: "hello".to_owned() };
    let reply = kernel.deliver("asker", Caller::Operator, encode(&Asker::Remember(note.clone()))).await.unwrap();
    assert_eq!(postcard::from_bytes::<Asked>(&reply).unwrap(), Asked::Remembered(Some(note)));
    let table = kernel.table("proof:notes@1");
    let event = &table[&encode(&"first")];
    let author = Caller::Component(Placement { component: "asker".to_owned(), host: "one".to_owned() });
    assert_eq!(event.author, author);
}

// A deploy tool reads each type a built component asks, answers, publishes and reads, with its
// schema hash, and the two ends of a route agree.
#[test]
fn a_built_component_states_each_type_it_carries_and_its_hash() {
    let echo = host::carried(&guest("echo")).unwrap();
    let answered = Carried::new(locket::Carried::Answered, "proof:echo@1", request_hash::<Echo>());
    assert_eq!(echo, [answered.clone()]);

    let asker = host::carried(&guest("asker")).unwrap();
    let notes = event_hash::<Note>();
    assert_eq!(
        asker,
        [
            Carried::new(locket::Carried::Asked, "proof:echo@1", request_hash::<Echo>()),
            Carried::new(locket::Carried::Answered, "proof:asker@1", request_hash::<Asker>()),
            Carried::new(locket::Carried::Published, "proof:notes@1", notes),
            Carried::new(locket::Carried::Read, "proof:notes@1", notes),
        ]
    );
    let asked = asker.iter().find(|c| c.kind == locket::Carried::Asked as u8).unwrap();
    assert_eq!((&asked.name, asked.hash), (&answered.name, answered.hash), "both ends of the route agree");

    let greedy = host::carried(&guest("greedy")).unwrap();
    assert_eq!(greedy, [Carried::new(locket::Carried::Handled, "proof:notes@1", notes)]);
}

// A component is held to its world: one that imports what its world does not state is refused.
#[test]
fn a_component_that_imports_more_than_its_world_is_refused() {
    let engine = wasmtime::Engine::default();
    let load = |name| Component::new(&engine, guest(name)).unwrap();
    assert_eq!(host::check(&engine, &load("echo"), &world("echo")), Ok(()));
    assert_eq!(host::check(&engine, &load("asker"), &world("asker")), Ok(()));
    let greedy = host::check(&engine, &load("greedy"), &world("greedy"));
    let filesystem = Unstated::Import("wasi:filesystem/preopens@0.3.2".to_owned());
    assert!(greedy.as_ref().is_err_and(|unstated| unstated.contains(&filesystem)), "{greedy:?}");
    let swapped = host::check(&engine, &load("echo"), &world("asker"));
    assert_eq!(
        swapped,
        Err(vec![
            Unstated::Export("proof:echo/answer@1".to_owned()),
            Unstated::Export("wasi:cli/run@0.3".to_owned()),
            Unstated::Missing("proof:asker/answer@1".to_owned()),
        ])
    );
}

// `asker` on one kernel reaches `echo` on another over `locket/kernel/1`; the caller `echo`
// sees names the first host, which the second knows by the connection's key.
#[tokio::test(flavor = "multi_thread")]
async fn an_ask_reaches_a_component_of_another_kernel_naming_the_first_host() {
    let network = net::Loopback::default();
    let one = Kernel::bind("one", &network).await;
    let two = Kernel::bind("two", &network).await;
    one.knows(&two);
    two.knows(&one);
    two.load("echo", &guest("echo")).unwrap();
    one.load("asker", &guest("asker")).unwrap();
    one.route("proof:echo@1", &two, "echo");

    let started = Instant::now();
    let far = relay(&one, "asker", held("far", 0)).await.unwrap();
    let first = started.elapsed();
    let started = Instant::now();
    let rounds = 100;
    for _ in 0..rounds {
        relay(&one, "asker", held("again", 0)).await.unwrap();
    }
    eprintln!("first ask between kernels {first:?}; one ask between kernels {:?}", started.elapsed() / rounds);
    assert_eq!(far.text, "far");
    assert_eq!(far.caller, Seen::Component { component: "asker".to_owned(), host: "one".to_owned() });

    let asks = (0..50).map(|i| relay(&one, "asker", held(i.to_string(), 200)));
    let replies = join_all(asks).await;
    assert!(replies.iter().all(Result::is_ok));
    assert_eq!(replies.iter().map(|r| r.as_ref().unwrap().peak).max(), Some(50));
}
