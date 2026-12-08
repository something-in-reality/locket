//! `log`: events by key and by offset, a watch that waits for the next, a conditional publish,
//! and a removal.

use std::time::Duration;

use kernel::test::Locket;
use locket::log::{Conflict, Expected};
use locket::{Client as _, Principal, Result};
use tests::{locket, proof, start};
use tokio::time::Instant;
use verify::proofs::Proof;

/// Returns a started locket of one host.
async fn one_host(seed: u64) -> Locket {
    start(locket(seed, &["one"])).await
}

#[tokio::test(start_paused = true)]
async fn log_returns_each_keys_newest_event_and_the_topics_history_in_order() -> Result<()> {
    let locket = one_host(3).await;
    let operator = locket.operator();
    let events = [proof("a", 1), proof("b", 1), proof("a", 2)];
    let mut offsets = Vec::new();
    for event in &events {
        offsets.push(operator.publish(event).await?);
    }
    assert!(
        offsets.windows(2).all(|pair| pair[0] < pair[1]),
        "{offsets:?}"
    );

    let newest = operator
        .get::<Proof>(&"a".into())
        .await?
        .expect("`a` holds an event");
    assert_eq!(newest.offset, offsets[2]);
    assert_eq!(newest.author, Principal::Operator);
    assert_eq!(newest.key, "a");
    assert_eq!(newest.value.as_ref(), Some(&events[2]));
    assert_eq!(operator.get::<Proof>(&"c".into()).await?, None);

    let values = |records: Vec<locket::Record<Proof>>| -> Vec<Option<Proof>> {
        records.into_iter().map(|record| record.value).collect()
    };
    let listed = operator.list::<Proof>(None, 10).await?;
    assert_eq!(
        values(listed),
        [Some(events[2].clone()), Some(events[1].clone())]
    );
    let after = operator.list::<Proof>(Some(&"a".into()), 10).await?;
    assert_eq!(values(after), [Some(events[1].clone())]);
    let limited = operator.list::<Proof>(None, 1).await?;
    assert_eq!(values(limited), [Some(events[2].clone())]);

    let history = operator.range::<Proof>(None, 10).await?;
    let read: Vec<u64> = history.iter().map(|record| record.offset).collect();
    assert_eq!(read, offsets);
    assert_eq!(values(history), events.clone().map(Some));
    let tail = operator.range::<Proof>(Some(offsets[0]), 1).await?;
    assert_eq!(values(tail), [Some(events[1].clone())]);
    let none = operator.range::<Proof>(Some(offsets[2]), 10).await?;
    assert!(none.is_empty(), "{none:?}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_watch_waits_for_the_next_publish() -> Result<()> {
    let locket = one_host(3).await;
    let operator = locket.operator();
    let first = operator.publish(&proof("a", 1)).await?;
    let began = Instant::now();
    let later = async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        operator.publish(&proof("b", 1)).await
    };
    let (watched, published) = tokio::join!(operator.watch::<Proof>(Some(first), 10), later);
    let (watched, published) = (watched?, published?);
    assert!(began.elapsed() >= Duration::from_secs(5));
    let offsets: Vec<u64> = watched.iter().map(|record| record.offset).collect();
    assert_eq!(offsets, [published]);
    assert_eq!(watched[0].value, Some(proof("b", 1)));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_conditional_publish_happens_only_where_the_keys_newest_event_is_as_expected()
-> Result<()> {
    let locket = one_host(3).await;
    let operator = locket.operator();
    let first = operator
        .publish_if(&proof("a", 1), Expected::Absent)
        .await?;
    let first = first.expect("`a` holds no event");
    let again = operator
        .publish_if(&proof("a", 2), Expected::Absent)
        .await?;
    assert_eq!(again, Err(Conflict(Some(first))));
    let stale = operator
        .publish_if(&proof("a", 2), Expected::At(first + 100))
        .await?;
    assert_eq!(stale, Err(Conflict(Some(first))));
    let none = operator
        .publish_if(&proof("b", 1), Expected::At(first))
        .await?;
    assert_eq!(none, Err(Conflict(None)));

    let second = operator
        .publish_if(&proof("a", 2), Expected::At(first))
        .await?;
    let second = second.expect("`a`'s newest event is at `first`");
    let newest = operator
        .get::<Proof>(&"a".into())
        .await?
        .expect("`a` holds an event");
    assert_eq!((newest.offset, newest.value), (second, Some(proof("a", 2))));
    assert_eq!(operator.get::<Proof>(&"b".into()).await?, None);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_removal_is_its_keys_newest_event_and_leaves_the_key_out_of_the_list() -> Result<()> {
    let locket = one_host(3).await;
    let operator = locket.operator();
    operator.publish(&proof("a", 1)).await?;
    let kept = operator.publish(&proof("b", 1)).await?;
    let removed = operator.remove::<Proof>(&"a".into()).await?;
    assert!(removed > kept);

    let newest = operator
        .get::<Proof>(&"a".into())
        .await?
        .expect("`a` holds its removal");
    assert_eq!((newest.offset, newest.value), (removed, None));
    let listed = operator.list::<Proof>(None, 10).await?;
    let keys: Vec<String> = listed.into_iter().map(|record| record.key).collect();
    assert_eq!(keys, ["b"]);
    let history = operator.range::<Proof>(Some(kept), 10).await?;
    let tail: Vec<(u64, Option<Proof>)> = history
        .into_iter()
        .map(|record| (record.offset, record.value))
        .collect();
    assert_eq!(tail, [(removed, None)]);

    let republished = operator
        .publish_if(&proof("a", 3), Expected::Absent)
        .await?;
    assert!(
        republished.is_ok(),
        "a removed key is absent: {republished:?}"
    );
    Ok(())
}
