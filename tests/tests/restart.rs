//! A trap: the requests the instance holds get `Error::Retry`, and a new instance starts after a
//! backoff and serves.

use std::time::Duration;

use echo::{Echo, Said, Say, Trap, Wait};
use locket::kernel::State;
use locket::{Client as _, Error, Interface, Package as _};
use tests::{at, client, eventually, locket, retried, start, state, wasm};
use tokio::time::Instant;

/// The first wait before a trapped component starts again.
const BACKOFF: Duration = Duration::from_secs(1);

#[tokio::test(start_paused = true)]
async fn a_trap_retries_the_requests_in_flight_and_the_instance_restarts_after_a_backoff() {
    let builder = locket(7, &["one"]).component("echo", wasm("echo"), &["one"]);
    let locket = start(client(
        builder,
        "caller",
        &["one"],
        &[(Echo::NAME, Interface::Client)],
    ))
    .await;
    let caller = &locket.host("one").native("caller");

    let waiting = caller.send(Wait(60_000_000_000));
    let trap = async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        caller.send(Trap).await
    };
    let (waited, trapped) = tokio::join!(waiting, trap);
    let ended = Instant::now();
    assert!(matches!(waited, Err(Error::Retry(_))), "{waited:?}");
    assert!(matches!(trapped, Err(Error::Retry(_))), "{trapped:?}");

    let one = locket.host("one");
    let restarting = || matches!(state(one, "echo"), Some(State::Restarting(_))).then_some(());
    eventually("`echo` restarts", restarting).await;

    let answered = retried("a text", move || caller.send(Say("again".into()))).await;
    assert!(
        ended.elapsed() >= BACKOFF,
        "served again after {:?}",
        ended.elapsed()
    );
    assert_eq!(
        answered,
        Said {
            text: "again".into(),
            principal: at("caller", "one")
        }
    );
    assert_eq!(state(one, "echo"), Some(State::Running));
}
