//! A trap: the requests the instance holds get `Error::Retry`, and a new instance starts after a
//! backoff and serves.

use std::time::Duration;

use locket::kernel::State;
use locket::{Client as _, Error, Principal};
use tests::{eventually, locket, on, retried, start, state, wasm};
use tokio::time::Instant;

/// The first wait before a trapped component starts again.
const BACKOFF: Duration = Duration::from_secs(1);

#[tokio::test(start_paused = true)]
async fn a_trap_retries_the_requests_in_flight_and_the_instance_restarts_after_a_backoff() {
    let builder = locket(7, &["one"]).component("echo", wasm("echo"), on(&["one"]));
    let locket = start(builder).await;
    locket.running().await;
    let operator = locket.operator();

    let waiting = operator.send(&echo::Request::Wait(60_000_000_000));
    let trap = async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        operator.send(&echo::Request::Trap).await
    };
    let (waited, trapped) = tokio::join!(waiting, trap);
    let ended = Instant::now();
    assert!(matches!(waited, Err(Error::Retry(_))), "{waited:?}");
    assert!(matches!(trapped, Err(Error::Retry(_))), "{trapped:?}");

    let one = locket.host("one");
    let restarting = || matches!(state(one, "echo"), Some(State::Restarting(_))).then_some(());
    eventually("`echo` restarts", restarting).await;

    let request = echo::Request::Echo("again".into());
    let answered = retried("an echo", || operator.send(&request)).await;
    assert!(
        ended.elapsed() >= BACKOFF,
        "served again after {:?}",
        ended.elapsed()
    );
    let expected = echo::Response::Echo {
        text: "again".into(),
        principal: Principal::Operator,
    };
    assert_eq!(answered, expected);
    assert_eq!(state(one, "echo"), Some(State::Running));
}
