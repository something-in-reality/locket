//! A consumer: `notifier` on two hosts, one replica active at a time, takes every event of
//! `verify:proofs@1` at least once in the topic's order; the standby takes over once the active
//! replica's host is partitioned away and its lease ends; a retried event is taken again with
//! backoff before the next, and a rejected one is recorded on `locket:dead-letter`.

use std::collections::BTreeSet;
use std::time::Duration;

use kernel::Native;
use kernel::test::Locket;
use locket::log::DeadLetter;
use locket::mail::Message;
use locket::{Client as _, Error, Event as _, Interface, Package as _, Request as _};
use tests::{
    Mailbox, Sent, at, client, eventually, host_of, locket, mail_settings, prove, start, wasm,
    with_notifier,
};
use verify::proofs::Proof;
use verify::prover::Prove;

/// How long a test waits once every message is in, for any sent again.
const SETTLE: Duration = Duration::from_secs(30);

/// How long a consumer's replica holds its lease: `log`'s.
const LEASE: Duration = Duration::from_secs(60);

/// Returns a started locket of `one`, the store host, which runs `prover`, a mail handler of
/// `mailbox` and `asker`, which asks for proofs and reads the dead letters; and of `two` and
/// `three`, which run `notifier`.
async fn replicated(seed: u64, mailbox: &Mailbox) -> Locket {
    let builder = with_notifier(locket(seed, &["one", "two", "three"]), &["two", "three"])
        .component("prover", wasm("prover"), &["one"])
        .native("mail", &["one"], Message::NAME, mailbox.handler());
    let imports = [
        (Prove::PACKAGE, Interface::Client),
        (DeadLetter::TOPIC, Interface::Reader),
    ];
    start(client(builder, "asker", &["one"], &imports)).await
}

/// Returns `asker` on `one`.
fn asker(locket: &Locket) -> Native {
    locket.host("one").native("asker")
}

/// Returns the message `notifier` sends of the proof of `workload` in `steps` steps.
fn message(workload: &str, steps: u32) -> Message {
    let proof = tests::proof(workload, steps, at("asker", "one"));
    notifier::message(&mail_settings(), &proof)
}

/// Waits until `mailbox` accepts `count` messages, then a while longer; returns what it was sent.
async fn settled(mailbox: &Mailbox, count: usize) -> Vec<Sent> {
    let accepted = || (mailbox.accepted().len() >= count).then_some(());
    eventually(&format!("{count} messages accepted"), accepted).await;
    tokio::time::sleep(SETTLE).await;
    mailbox.sent()
}

#[tokio::test(start_paused = true)]
async fn one_replica_takes_every_event_at_least_once_in_the_topics_order() {
    let mailbox = Mailbox::accepting();
    let locket = replicated(4, &mailbox).await;
    let asker = asker(&locket);
    let workloads: Vec<String> = (0..8).map(|i| format!("workload-{i}")).collect();
    for workload in &workloads {
        prove(&asker, workload, 1).await;
    }

    let sent = settled(&mailbox, workloads.len()).await;
    let mut first = Vec::new();
    for sent in &sent {
        if !first.contains(&sent.message) {
            first.push(sent.message.clone());
        }
    }
    let expected: Vec<Message> = workloads
        .iter()
        .map(|workload| message(workload, 1))
        .collect();
    assert_eq!(first, expected, "{sent:#?}");
    let replicas: BTreeSet<&str> = sent.iter().map(|sent| host_of(&sent.principal)).collect();
    assert_eq!(replicas.len(), 1, "{sent:#?}");
}

#[tokio::test(start_paused = true)]
async fn the_standby_takes_over_once_the_active_replicas_host_is_partitioned_and_its_lease_ends() {
    let mailbox = Mailbox::accepting();
    let locket = replicated(5, &mailbox).await;
    let asker = asker(&locket);
    prove(&asker, "before", 1).await;
    let before = settled(&mailbox, 1).await;
    let active = host_of(&before[0].principal).to_owned();
    let standby = if active == "two" { "three" } else { "two" };

    let (one, cut) = (locket.host("one").id(), locket.host(&active).id());
    locket.network().partition(one, cut);
    prove(&asker, "after", 1).await;
    let sent = settled(&mailbox, 2).await;
    let after: Vec<&Sent> = sent
        .iter()
        .filter(|sent| sent.message == message("after", 1))
        .collect();
    assert!(!after.is_empty(), "{sent:#?}");
    assert!(
        after
            .iter()
            .all(|sent| sent.principal == at("notifier", standby)),
        "{sent:#?}"
    );
    let waited = after[0].at - before[0].at;
    assert!(waited >= LEASE, "taken over after {waited:?}");
}

#[tokio::test(start_paused = true)]
async fn a_retried_event_is_taken_again_with_backoff_before_the_next() {
    let flaky = message("flaky", 1);
    let retried = flaky.clone();
    let mailbox = Mailbox::new(move |message, before| match before {
        0 | 1 if *message == retried => Err(Error::Retry("the mail server is busy".into())),
        _ => Ok(()),
    });
    let locket = replicated(6, &mailbox).await;
    let asker = asker(&locket);
    prove(&asker, "flaky", 1).await;
    prove(&asker, "steady", 1).await;

    let sent = settled(&mailbox, 2).await;
    let attempts: Vec<(&Message, bool)> = sent
        .iter()
        .map(|sent| (&sent.message, sent.result.is_ok()))
        .collect();
    let steady = message("steady", 1);
    assert_eq!(
        attempts,
        [
            (&flaky, false),
            (&flaky, false),
            (&flaky, true),
            (&steady, true)
        ],
        "{sent:#?}"
    );
    let (first, second) = (sent[1].at - sent[0].at, sent[2].at - sent[1].at);
    assert!(
        first >= Duration::from_secs(1),
        "taken again after {first:?}"
    );
    assert!(
        second > first,
        "taken again after {first:?}, then {second:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_rejected_event_is_recorded_on_the_dead_letter_topic_and_the_consumer_moves_on() {
    let refused = message("refused", 1);
    let rejected = refused.clone();
    let mailbox = Mailbox::new(move |message, _| {
        if *message == rejected {
            return Err(Error::Reject("no such mailbox".into()));
        }
        Ok(())
    });
    let locket = replicated(7, &mailbox).await;
    let asker = asker(&locket);
    let offset = prove(&asker, "refused", 1).await.offset;
    prove(&asker, "next", 1).await;

    let sent = settled(&mailbox, 1).await;
    assert_eq!(mailbox.accepted(), [message("next", 1)]);
    assert_eq!(sent.len(), 2, "{sent:#?}");
    let key = ("notifier".to_owned(), Proof::TOPIC.to_owned(), offset);
    let letter = asker
        .get::<DeadLetter>(&key)
        .await
        .expect("the dead letters read");
    let letter = letter.and_then(|record| record.value);
    let expected = DeadLetter {
        consumer: "notifier".into(),
        topic: Proof::TOPIC.into(),
        offset,
        reason: "no such mailbox".into(),
    };
    assert_eq!(letter, Some(expected));
}
