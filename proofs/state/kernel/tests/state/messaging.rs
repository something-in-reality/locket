//! `locket:messaging` over the log: a message published reaches the exported handler, and one it
//! fails is handed to it again.

use state::subscription;
use wasmtime::StoreLimits;

use super::{App, log, until};

type Handled = (Vec<(String, Vec<u8>, u32)>,);

#[tokio::test(flavor = "multi_thread")]
async fn a_published_message_reaches_the_handler_and_one_it_fails_is_handed_again() {
    let app = App::start(log(&["orders"]), StoreLimits::default()).await;
    tokio::spawn(subscription::consume(
        app.instance.clone(),
        "orders".to_owned(),
    ));
    for data in ["first", "fail-once", "last"] {
        let (published,) = app
            .call::<_, (Result<(), String>,)>(
                "publish",
                ("orders".to_owned(), data.as_bytes().to_vec()),
            )
            .await;
        published.expect("published");
    }
    let (handled,) = until(
        || app.call::<(), Handled>("handled", ()),
        |(handled,)| handled.len() == 3,
    )
    .await;
    let expected = [("first", 1), ("fail-once", 2), ("last", 1)]
        .map(|(data, attempt)| ("orders".to_owned(), data.as_bytes().to_vec(), attempt));
    assert_eq!(handled, expected);
}
