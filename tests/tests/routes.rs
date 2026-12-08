//! A request from one component to another, on its own host and on another: the handler sees
//! the sender as the kernel names it.

use locket::mail::Message;
use locket::{Client as _, Placement, Principal, Request as _};
use tests::{Mailbox, eventually, locket, on, proof, retried, start, with_notifier};

/// Returns the principal a mail handler on `mail` sees, sent a message by `notifier` on `one`.
async fn sender_seen_on(seed: u64, mail: &str) -> Principal {
    let mailbox = Mailbox::accepting();
    let builder = with_notifier(locket(seed, &["one", "two"]), &["one"]).native(
        "mail",
        on(&[mail]),
        Message::PACKAGE,
        mailbox.handler(),
    );
    let locket = start(builder).await;
    let event = proof("sha-chain", 64);
    retried("the proof's publish", || locket.operator().publish(&event)).await;
    let first = || mailbox.sent().into_iter().next();
    eventually("a message", first).await.principal
}

/// The principal of `notifier` on the host `one`.
fn notifier_on_one() -> Principal {
    Principal::Component(Placement {
        component: "notifier".into(),
        host: "one".into(),
    })
}

#[tokio::test(start_paused = true)]
async fn a_handler_on_the_senders_host_sees_the_sending_component() {
    assert_eq!(sender_seen_on(1, "one").await, notifier_on_one());
}

#[tokio::test(start_paused = true)]
async fn a_handler_on_another_host_sees_the_sending_component_on_its_host() {
    assert_eq!(sender_seen_on(1, "two").await, notifier_on_one());
}
