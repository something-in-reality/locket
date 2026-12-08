//! The network between hosts: requests succeed by retry through loss and delay; a partitioned
//! host's watch resumes once the partition heals and sees every event; one seed gives one run.

use std::collections::BTreeSet;
use std::time::Duration;

use locket::mail::Message;
use locket::nix::{Run, State};
use locket::{Client as _, Error, Request as _};
use tests::{Mailbox, eventually, host_of, locket, on, proof, retried, start, with_notifier};
use tokio::time::Instant;

/// The workloads the lossy run publishes.
const WORKLOADS: usize = 8;

/// What a lossy run's mail handler was sent, in order: the sender's host, the subject, and the
/// time since the network turned lossy.
type Mail = Vec<(String, String, Duration)>;

/// Runs `notifier` on `two` against `log` on `one` through a network that drops 30% of
/// requests and delays each by 1 to 40 ms, publishing [`WORKLOADS`] proofs; returns the mail.
async fn lossy(seed: u64) -> Mail {
    let mailbox = Mailbox::accepting();
    let builder = with_notifier(locket(seed, &["one", "two"]), &["two"]).native(
        "mail",
        on(&["two"]),
        Message::PACKAGE,
        mailbox.handler(),
    );
    let locket = start(builder).await;
    let began = Instant::now();
    locket.network().loss(0.3);
    locket
        .network()
        .delay(Duration::from_millis(1)..Duration::from_millis(40));
    for i in 0..WORKLOADS {
        let event = proof(&format!("workload-{i}"), 1);
        retried("a proof's publish", || locket.operator().publish(&event)).await;
    }
    let mailed = || (mailbox.accepted().len() >= WORKLOADS).then_some(());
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
    assert!(mail.iter().all(|(host, _, _)| host == "two"));
}

#[tokio::test(start_paused = true)]
async fn the_same_seed_reproduces_the_same_order_of_events() {
    let first = lossy(18).await;
    let second = lossy(18).await;
    assert_eq!(first, second);
}

#[tokio::test(start_paused = true)]
async fn a_partitioned_hosts_watch_resumes_after_the_partition_heals_and_sees_every_event() {
    let locket = start(locket(28, &["one", "two"])).await;
    let (one, two) = (locket.host("one").id(), locket.host("two").id());
    let runs: Vec<Run> = (0..6)
        .map(|i| Run {
            derivation: format!("/nix/store/{i}m3k8p5q6r2v4w6x8y0h1b9fzn4s2c0d-site.drv"),
            state: State::Building { host: "one".into() },
        })
        .collect();

    let watch = async {
        let (mut seen, mut after, mut refused) = (Vec::new(), None, 0);
        while seen.len() < runs.len() {
            match locket.host("two").watch::<Run>(after, 16).await {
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
        let operator = locket.operator();
        for run in &runs[..3] {
            operator.publish(run).await.expect("published");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        locket.network().partition(one, two);
        for run in &runs[3..] {
            operator.publish(run).await.expect("published");
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
        locket.network().heal(one, two);
    };
    let ((seen, refused), ()) = tokio::join!(watch, script);
    assert_eq!(seen, runs);
    assert!(refused > 0, "the partition refused no watch");
}
