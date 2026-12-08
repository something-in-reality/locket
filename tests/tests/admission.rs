//! Admission: a request reaches a component only where the declaration routes its principal
//! there; a host reads the declaration and does not publish it.

use identity::SecretKey;
use kernel::Wire as _;
use kernel::wire::{Request, Sender};
use locket::declaration::Declaration;
use locket::mail::Message;
use locket::{Client as _, Error, Interface, Request as _};
use tests::{Mailbox, locket, on, start, with_notifier};

/// Returns a message for the mail handler.
fn message() -> Message {
    Message {
        from: tests::FROM.into(),
        to: vec![tests::TO.into()],
        subject: "Hello".into(),
        text: "Hello.".into(),
        html: None,
    }
}

#[tokio::test(start_paused = true)]
async fn a_host_is_refused_a_package_no_route_gives_it() {
    let mailbox = Mailbox::accepting();
    let builder = locket(2, &["one", "two"]).native(
        "mail",
        on(&["one"]),
        Message::PACKAGE,
        mailbox.handler(),
    );
    let locket = start(builder).await;
    for host in ["one", "two"] {
        let sent = locket.host(host).send(&message()).await;
        assert!(matches!(sent, Err(Error::Reject(_))), "`{host}`: {sent:?}");
    }
    let sent = mailbox.sent();
    assert!(sent.is_empty(), "{sent:?}");
}

#[tokio::test(start_paused = true)]
async fn a_host_reads_the_declaration_and_may_not_publish_it() {
    let locket = start(locket(2, &["one", "two"])).await;
    let host = locket.host("two");
    let read = host.get::<Declaration>(&()).await;
    let record = read
        .expect("a host reads the declaration")
        .expect("a declaration");
    assert_eq!(record.value.as_ref(), Some(locket.declaration()));

    let published = host.publish(locket.declaration()).await;
    assert!(matches!(published, Err(Error::Reject(_))), "{published:?}");
    let again = host.get::<Declaration>(&()).await;
    let again = again
        .expect("a host reads the declaration")
        .expect("a declaration");
    assert_eq!(again.offset, record.offset);
}

#[tokio::test(start_paused = true)]
async fn nothing_reaches_a_component_from_a_sender_the_declaration_does_not_route_there() {
    let mailbox = Mailbox::accepting();
    let builder = with_notifier(locket(2, &["one", "two"]), &["one"]).native(
        "mail",
        on(&["one"]),
        Message::PACKAGE,
        mailbox.handler(),
    );
    let locket = start(builder).await;
    let (one, two) = (locket.host("one").id(), locket.host("two").id());
    let stranger = SecretKey::from_bytes(&[2; 32]).public();
    // An endpoint no host is, naming a component; a host naming a component it does not run, or
    // none; a component the declaration routes elsewhere.
    let senders = [
        (stranger, Some("notifier")),
        (two, Some("notifier")),
        (two, None),
        (one, Some("log")),
    ];
    for (from, component) in senders {
        let request = Request {
            sender: Sender {
                component: component.map(str::to_owned),
                token: None,
            },
            target: "mail".into(),
            package: Message::PACKAGE.into(),
            interface: Interface::Client,
            bytes: locket::encode(&message()),
        };
        let sent = locket.network().wire(from).send(one, request).await;
        assert!(
            matches!(sent, Err(Error::Reject(_))),
            "`{from}` as {component:?}: {sent:?}"
        );
    }
    let sent = mailbox.sent();
    assert!(sent.is_empty(), "{sent:?}");
}
