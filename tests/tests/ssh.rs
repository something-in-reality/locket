//! `ssh` on the simulated locket, each test named as the rule it states. The operator opens a
//! session as the command does; `ssh` runs on every host, and sshd is a program that echoes its
//! standard input.

use std::assert_matches;

use bytes::Bytes;
use futures::channel::mpsc::{self, UnboundedSender};
use futures::{StreamExt as _, TryStreamExt as _};
use identity::EndpointId;
use kernel::Message;
use locket_test::{LOCKET, Sim};
use schema::native::{KERNEL, SSH};
use schema::ssh::Open;
use schema::test::{GUEST, LAPTOP};
use schema::{Error, Name, Placement};

/// Returns the request that opens a session, and the sender of its input, whose end is the
/// session's.
fn open() -> (Message<Open>, UnboundedSender<schema::Result<Bytes>>) {
    let (input, pipe) = mpsc::unbounded();
    let request = Message {
        value: Open,
        streams: vec![Box::pin(pipe)],
    };
    (request, input)
}

#[tokio::test(start_paused = true)]
async fn bytes_sent_on_a_session_come_back_in_order() {
    let sim = Sim::builder(LOCKET).release(&[]).start().await;
    sim.settled().await;
    let sent: Vec<u8> = (0..=255u8).cycle().take(300_000).collect();
    let (request, input) = open();
    for chunk in sent.chunks(16 * 1024) {
        input
            .unbounded_send(Ok(Bytes::copy_from_slice(chunk)))
            .expect("the session reads its input");
    }
    drop(input);
    let response = sim
        .request::<Open>(&Name::from_static(SSH), Some(&GUEST), request)
        .await;
    let output = response.expect("a session").streams.into_iter().next();
    let read: Vec<Bytes> = output
        .expect("a session stream")
        .try_collect()
        .await
        .expect("a clean end");
    let read: Vec<u8> = read.concat();
    assert!(read == sent, "the output differs from the input");
}

#[tokio::test(start_paused = true)]
async fn a_request_for_a_session_from_a_component_the_declaration_does_not_route_is_refused() {
    let sim = Sim::builder(LOCKET).release(&[]).start().await;
    sim.settled().await;
    let kernel = Name::from_static(KERNEL);
    let sender = Placement {
        component: kernel,
        host: LAPTOP,
    };
    let (request, _input) = open();
    let opened = sim
        .request_as::<Open>(&sender, &Name::from_static(SSH), Some(&GUEST), request)
        .await;
    assert_matches!(opened, Err(Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn a_cut_connection_ends_the_session_with_an_error() {
    let sim = Sim::builder(LOCKET).seed(0).release(&[]).start().await;
    sim.settled().await;
    let (request, input) = open();
    let response = sim
        .request::<Open>(&Name::from_static(SSH), Some(&GUEST), request)
        .await;
    let output = response.expect("a session").streams.into_iter().next();
    let output = output.expect("a session stream");
    let before = Bytes::from_static(b"before the cut");
    input
        .unbounded_send(Ok(before.clone()))
        .expect("the session reads its input");
    sim.network().carried(before.len() as u64, 0).await;
    let operator = EndpointId::from(schema::test::root(0).child(&schema::test::LOCKET).id());
    sim.network().partition(operator, sim.kernel(&GUEST).id());
    let ended: Vec<schema::Result<Bytes>> = output.collect().await;
    assert_matches!(ended.last(), Some(Err(_)));
}
