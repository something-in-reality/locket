//! The network between hosts: requests succeed by retry through loss and delay; a partitioned
//! host's watch resumes once the partition heals and sees every event; one seed gives one run.

use std::collections::BTreeSet;
use std::time::Duration;

use locket::mail::Message;
use locket::{Client as _, Error, Event as _, Interface, Package as _, Request as _};
use tests::{
    Mailbox, Note, client, eventually, host_of, locket, prove, start, wasm, with_notifier,
};
use tokio::time::Instant;
use verify::prover::Prove;

/// The workloads the lossy run proves.
const WORKLOADS: usize = 8;

/// What a lossy run's mail handler was sent, in order: the sender's host, the subject, and the
/// time since the network turned lossy.
type Mail = Vec<(String, String, Duration)>;

/// Runs `asker` on `one`, the store host, asking `prover` on `two` for [`WORKLOADS`] proofs,
/// which `notifier` on `three` mails to a handler on `two`, through a network that drops 30% of
/// requests and delays each by 1 to 40 ms; returns the mail.
async fn lossy(seed: u64) -> Mail {
    let mailbox = Mailbox::accepting();
    let builder = with_notifier(locket(seed, &["one", "two", "three"]), &["three"])
        .component("prover", wasm("prover"), &["two"])
        .native("mail", &["two"], Message::NAME, mailbox.handler());
    let locket = start(client(
        builder,
        "asker",
        &["one"],
        &[(Prove::PACKAGE, Interface::Client)],
    ))
    .await;
    let began = Instant::now();
    locket.network().loss(0.3);
    locket
        .network()
        .delay(Duration::from_millis(1)..Duration::from_millis(40));
    let asker = locket.host("one").native("asker");
    for i in 0..WORKLOADS {
        prove(&asker, &format!("workload-{i}"), 1).await;
    }
    let mailed = || {
        let subjects: BTreeSet<String> = mailbox
            .accepted()
            .into_iter()
            .map(|message| message.subject)
            .collect();
        (subjects.len() >= WORKLOADS).then_some(())
    };
    eventually("every proof mailed", mailed).await;
    let sent = mailbox.sent().into_iter();
    sent.map(|sent| {
        let host = host_of(&sent.principal).to_owned();
        (host, sent.message.subject, sent.at - began)
    })
    .collect()
}

#[tokio::test(start_paused = true)]
async fn requests_between_hosts_succeed_by_retry_through_loss_and_delay() {
    let mail = lossy(8).await;
    let subjects: BTreeSet<&str> = mail
        .iter()
        .map(|(_, subject, _)| subject.as_str())
        .collect();
    let expected: Vec<String> = (0..WORKLOADS)
        .map(|i| format!("Proof of workload-{i}"))
        .collect();
    let expected: BTreeSet<&str> = expected.iter().map(String::as_str).collect();
    assert_eq!(subjects, expected);
    assert!(mail.iter().all(|(host, _, _)| host == "three"));
}

#[tokio::test(start_paused = true)]
async fn the_same_seed_gives_the_same_run() {
    let first = lossy(18).await;
    let second = lossy(18).await;
    assert_eq!(first, second);
}

#[tokio::test(start_paused = true)]
async fn a_partitioned_hosts_watch_resumes_after_the_partition_heals_and_sees_every_event() {
    let topic = Note::TOPIC;
    let builder = client(
        locket(28, &["one", "two"]),
        "writer",
        &["one"],
        &[(topic, Interface::Producer)],
    );
    let locket = start(client(
        builder,
        "watcher",
        &["two"],
        &[(topic, Interface::Reader)],
    ))
    .await;
    let (one, two) = (locket.host("one").id(), locket.host("two").id());
    let notes: Vec<Note> = (0..6)
        .map(|i| Note::new(&format!("note-{i}"), "written"))
        .collect();

    let watch = async {
        let watcher = locket.host("two").native("watcher");
        let (mut seen, mut after, mut refused) = (Vec::new(), None, 0);
        while seen.len() < notes.len() {
            match watcher.watch::<Note>(after, 16).await {
                Ok(records) => {
                    after = records.last().map(|record| record.offset).or(after);
                    seen.extend(records.into_iter().filter_map(|record| record.value));
                }
                Err(Error::Retry(_)) => {
                    refused += 1;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(error) => panic!("the watch is refused: {error}"),
            }
        }
        (seen, refused)
    };
    let script = async {
        let writer = locket.host("one").native("writer");
        for note in &notes[..3] {
            writer.publish(note).await.expect("published");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        locket.network().partition(one, two);
        for note in &notes[3..] {
            writer.publish(note).await.expect("published");
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
        locket.network().heal(one, two);
    };
    let ((seen, refused), ()) = tokio::join!(watch, script);
    assert_eq!(seen, notes);
    assert!(refused > 0, "the partition refused no watch");
}
