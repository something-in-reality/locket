//! A consumer group: `notifier` on two hosts takes every event of `verify:proofs@1` once, each
//! key's events in their order on one replica; a retried event is taken again after a backoff,
//! and a rejected one is recorded on the dead-letter topic.

use std::collections::BTreeSet;
use std::time::Duration;

use kernel::test::Locket;
use locket::log::DeadLetter;
use locket::mail::Message;
use locket::{Client as _, Error, Event as _, Request as _};
use tests::{
    Mailbox, Sent, eventually, host_of, locket, mail_settings, on, proof, start, with_notifier,
};
use verify::proofs::Proof;

/// How long a test waits once every message is in, for any sent again.
const SETTLE: Duration = Duration::from_secs(30);

/// Returns a started locket of `one` and `two`, with `notifier` and a mail handler of `mailbox`
/// on each.
async fn group(seed: u64, mailbox: &Mailbox) -> Locket {
    let hosts = ["one", "two"];
    let builder = with_notifier(locket(seed, &hosts), &hosts).native(
        "mail",
        on(&hosts),
        Message::PACKAGE,
        mailbox.handler(),
    );
    start(builder).await
}

/// Returns the message `notifier` sends of `proof`.
fn message(proof: &Proof) -> Message {
    notifier::message(&mail_settings(), proof)
}

/// Waits until `mailbox` accepts `count` messages, then a while longer; returns what it was sent.
async fn settled(mailbox: &Mailbox, count: usize) -> Vec<Sent> {
    let accepted = || (mailbox.accepted().len() >= count).then_some(());
    eventually(&format!("{count} messages accepted"), accepted).await;
    tokio::time::sleep(SETTLE).await;
    mailbox.sent()
}

#[tokio::test(start_paused = true)]
async fn a_group_on_two_hosts_takes_every_event_once_in_each_keys_order() {
    let mailbox = Mailbox::accepting();
    let locket = group(4, &mailbox).await;
    let workloads: Vec<String> = (0..12).map(|i| format!("workload-{i}")).collect();
    let mut published = Vec::new();
    for steps in [1, 2] {
        for workload in &workloads {
            let event = proof(workload, steps);
            locket.operator().publish(&event).await.expect("published");
            published.push(event);
        }
    }

    let sent = settled(&mailbox, published.len()).await;
    assert_eq!(sent.len(), published.len(), "each event once: {sent:#?}");
    for workload in &workloads {
        let first = message(&proof(workload, 1));
        let second = message(&proof(workload, 2));
        let of: Vec<&Sent> = sent
            .iter()
            .filter(|sent| sent.message == first || sent.message == second)
            .collect();
        let order: Vec<&Message> = of.iter().map(|sent| &sent.message).collect();
        assert_eq!(order, [&first, &second], "`{workload}` in order");
        assert_eq!(
            host_of(&of[0].principal),
            host_of(&of[1].principal),
            "`{workload}` on one replica"
        );
    }
    let hosts: BTreeSet<&str> = sent.iter().map(|sent| host_of(&sent.principal)).collect();
    assert_eq!(hosts, BTreeSet::from(["one", "two"]));
}

#[tokio::test(start_paused = true)]
async fn a_retried_event_is_taken_again_after_a_backoff_before_its_keys_next() {
    let first = proof("flaky", 1);
    let second = proof("flaky", 2);
    let retried = message(&first);
    let mailbox = Mailbox::new(move |message, before| match before {
        0 if *message == retried => Err(Error::Retry("the mail server is busy".into())),
        _ => Ok(()),
    });
    let locket = group(4, &mailbox).await;
    for event in [&first, &second] {
        locket.operator().publish(event).await.expect("published");
    }

    let sent = settled(&mailbox, 2).await;
    let attempts: Vec<(&Message, bool)> = sent
        .iter()
        .map(|sent| (&sent.message, sent.result.is_ok()))
        .collect();
    let (first, second) = (message(&first), message(&second));
    assert_eq!(
        attempts,
        [(&first, false), (&first, true), (&second, true)],
        "{sent:#?}"
    );
    assert!(
        sent[1].at - sent[0].at >= Duration::from_secs(1),
        "taken again after {:?}",
        sent[1].at - sent[0].at
    );
}

#[tokio::test(start_paused = true)]
async fn a_rejected_event_lands_on_the_dead_letter_topic_and_its_group_moves_on() {
    let refused = proof("refused", 1);
    let next = proof("refused", 2);
    let rejected = message(&refused);
    let mailbox = Mailbox::new(move |message, _| {
        if *message == rejected {
            return Err(Error::Reject("no such mailbox".into()));
        }
        Ok(())
    });
    let locket = group(4, &mailbox).await;
    let operator = locket.operator();
    let offset = operator.publish(&refused).await.expect("published");
    operator.publish(&next).await.expect("published");

    let sent = settled(&mailbox, 1).await;
    assert_eq!(mailbox.accepted(), [message(&next)]);
    assert_eq!(sent.len(), 2, "{sent:#?}");
    let key = ("notifier".to_owned(), Proof::TOPIC.to_owned(), offset);
    let letter = operator
        .get::<DeadLetter>(&key)
        .await
        .expect("the dead letters read");
    let letter = letter.and_then(|record| record.value);
    assert_eq!(
        letter,
        Some(DeadLetter {
            group: "notifier".into(),
            topic: Proof::TOPIC.into(),
            offset,
            reason: "no such mailbox".into(),
        })
    );
}
