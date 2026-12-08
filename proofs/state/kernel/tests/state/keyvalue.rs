//! `locket:keyvalue` over the log: a value read back, a swap raced, a watcher told, a request
//! answered while another waits, and the time of a get and a set.

use std::time::{Duration, Instant};

use state::Log;
use state::log::{Entry, Event};
use state::subscription;
use wasmtime::StoreLimits;
use wasmtime::component::{ComponentType, Lift, Lower};

use super::{App, log, until};

/// The app's `contention`.
#[derive(ComponentType, Lift, Lower, Debug, PartialEq, Eq)]
#[component(record)]
struct Contention {
    failed: bool,
    current: Option<Vec<u8>>,
    retried: bool,
}

type Got = (Result<Option<Vec<u8>>, String>,);
type Set = (Result<(), String>,);
type Watched = (Vec<(String, Option<Vec<u8>>, Option<Vec<u8>>)>,);

fn owned(bucket: &str, key: &str) -> (String, String) {
    (bucket.to_owned(), key.to_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_set_is_read_back_and_a_swap_fails_with_cas_failed_once_the_key_has_changed() {
    let app = App::start(log(&["bucket"]), StoreLimits::default()).await;
    let (set,) = app
        .call::<_, Set>(
            "set",
            ("bucket".to_owned(), "k".to_owned(), b"one".to_vec()),
        )
        .await;
    set.expect("set");
    let (got,) = app.call::<_, Got>("get", owned("bucket", "k")).await;
    assert_eq!(got, Ok(Some(b"one".to_vec())));

    // The CAS reads `one`; `two` is set past it; the swap fails, and its handle holds `two`.
    let (contention,) = app
        .call::<_, (Result<Contention, String>,)>(
            "contend",
            (
                "bucket".to_owned(),
                "k".to_owned(),
                b"two".to_vec(),
                b"three".to_vec(),
            ),
        )
        .await;
    assert_eq!(
        contention,
        Ok(Contention {
            failed: true,
            current: Some(b"two".to_vec()),
            retried: true,
        })
    );
    let (got,) = app.call::<_, Got>("get", owned("bucket", "k")).await;
    assert_eq!(got, Ok(Some(b"three".to_vec())));
    assert_eq!(
        app.log.newest("bucket", "k").await.expect("the topic"),
        Some(Entry {
            offset: 2,
            value: Some(b"three".to_vec()),
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_watcher_is_told_a_keys_newest_value_and_reads_the_bucket_it_is_handed() {
    let app = App::start(log(&["settings"]), StoreLimits::default()).await;
    tokio::spawn(subscription::watch(
        app.instance.clone(),
        "settings".to_owned(),
    ));
    let watched = || app.call::<(), Watched>("watched", ());

    // Set by another producer, then by the app itself, then removed.
    let set = Event::set("a".to_owned(), b"1".to_vec());
    app.log
        .append("settings", set, None)
        .await
        .expect("appended");
    let (seen,) = until(watched, |(seen,)| seen.len() == 1).await;
    assert_eq!(
        seen,
        [("a".to_owned(), Some(b"1".to_vec()), Some(b"1".to_vec()))]
    );

    let (set,) = app
        .call::<_, Set>(
            "set",
            ("settings".to_owned(), "a".to_owned(), b"2".to_vec()),
        )
        .await;
    set.expect("set");
    let (seen,) = until(watched, |(seen,)| seen.len() == 2).await;
    assert_eq!(
        seen[1],
        ("a".to_owned(), Some(b"2".to_vec()), Some(b"2".to_vec()))
    );

    let removed = Event::remove("a".to_owned());
    app.log
        .append("settings", removed, None)
        .await
        .expect("appended");
    let (seen,) = until(watched, |(seen,)| seen.len() == 3).await;
    assert_eq!(seen[2], ("a".to_owned(), None, None));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_of_an_instance_completes_while_another_waits_inside_a_get() {
    const LATENCY: Duration = Duration::from_millis(50);
    let log = Log::default();
    log.declare("far", LATENCY);
    log.declare("near", Duration::ZERO);
    let app = App::start(log, StoreLimits::default()).await;
    let get = app.func::<(String, String), Got>("get").await;

    // The far request is two of `far`'s: the bucket's `open`, then its `get`.
    let instance = app.instance.clone();
    let far = tokio::spawn(async move {
        let started = Instant::now();
        let got = instance.call_func(get, owned("far", "k")).await;
        (got.expect("the far get answers"), started.elapsed())
    });
    tokio::time::sleep(Duration::from_millis(5)).await;
    let started = Instant::now();
    let (near,) = app
        .instance
        .call_func(get, owned("near", "k"))
        .await
        .expect("the near get answers");
    let near_time = started.elapsed();
    assert_eq!(near, Ok(None));
    assert!(!far.is_finished(), "the far get waits");
    let ((far,), far_time) = far.await.expect("joined");
    assert_eq!(far, Ok(None));
    assert!(
        near_time < LATENCY && far_time >= 2 * LATENCY,
        "{near_time:?} {far_time:?}"
    );
    println!("a get answered in {near_time:?} while one {LATENCY:?} away took {far_time:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_get_and_a_set_with_an_immediate_host_are_timed() {
    const COUNT: u32 = 10_000;
    let app = App::start(log(&["bucket"]), StoreLimits::default()).await;
    let (measured,) = app
        .call::<_, (Result<(u64, u64), String>,)>("measure", ("bucket".to_owned(), COUNT))
        .await;
    let (gets, sets) = measured.expect("measured");
    let each = |nanoseconds: u64| nanoseconds as f64 / f64::from(COUNT) / 1000.0;
    println!(
        "one get: {:.2} µs; one set: {:.2} µs ({COUNT} of each in the guest, timed by its monotonic clock)",
        each(gets),
        each(sets),
    );
}
