//! `log`: the ordered record of events.
//!
//! One totally ordered store of events on one host, in redb in the directory `/state`. Each
//! request is answered by the module `store` in one transaction; this one waits where a request
//! waits, wakes the requests waiting on a topic when it is appended to, stamps the time, and
//! sends `blob` the pins the store holds pending.
//!
//! The instance serves its requests concurrently on one thread. A transaction is opened,
//! written and committed with no `.await` between, so the requests interleave only between
//! transactions.

mod store;

use std::collections::BTreeMap;
use std::path::Path;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::future;
use locket::log::{Request, Response};
use locket::{Client as _, Principal, Result, pin as pins};
use wasip3::clocks::{monotonic_clock, system_clock};

use crate::store::{Outcome, Store, backoff};

locket::component! {
    "locket:log/handler" => handle,
}

/// The database, in the directory the grant `state` preopens.
const PATH: &str = "/state/log.redb";

/// Answers `request` from `principal`, waiting where it waits.
async fn handle(principal: Principal, request: Request) -> Result<Response> {
    let store = store()?;
    loop {
        match store.handle(&principal, &request, now())? {
            Outcome::Done { response, appended } => {
                if let Some(topic) = appended {
                    notify(&topic);
                    send_pins(store);
                }
                return Ok(response);
            }
            Outcome::Wait { topics, until } => wait(&topics, until).await,
        }
    }
}

/// Returns the store, opened at the first request, which also sends the pins left pending.
fn store() -> Result<&'static Store> {
    static STORE: OnceLock<Store> = OnceLock::new();
    if let Some(store) = STORE.get() {
        return Ok(store);
    }
    let store = Store::open(Path::new(PATH))?;
    let store = STORE.get_or_init(|| store);
    send_pins(store);
    Ok(store)
}

/// Returns the time, in nanoseconds since the Unix epoch.
fn now() -> u64 {
    let system_clock::Instant { seconds, nanoseconds } = system_clock::now();
    u64::try_from(seconds).map_or(0, |seconds| {
        seconds.saturating_mul(1_000_000_000).saturating_add(u64::from(nanoseconds))
    })
}

/// The requests waiting on each topic.
static WAITING: Mutex<BTreeMap<String, Vec<mpsc::UnboundedSender<()>>>> =
    Mutex::new(BTreeMap::new());

/// Returns once one of `topics` is appended to, or at `until`, in nanoseconds since the Unix
/// epoch.
async fn wait(topics: &[String], until: Option<u64>) {
    let (sender, mut appended) = mpsc::unbounded();
    {
        let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
        for topic in topics {
            let senders = waiting.entry(topic.clone()).or_default();
            senders.retain(|sender| !sender.is_closed());
            senders.push(sender.clone());
        }
    }
    let appended = pin!(appended.next());
    match until {
        None => {
            appended.await;
        }
        Some(until) => {
            let due = pin!(monotonic_clock::wait_for(until.saturating_sub(now())));
            future::select(appended, due).await;
        }
    }
}

/// Wakes the requests waiting on `topic`.
fn notify(topic: &str) {
    let senders = WAITING.lock().unwrap_or_else(PoisonError::into_inner).remove(topic);
    for sender in senders.into_iter().flatten() {
        // A request that stopped waiting has nothing to wake.
        let _ = sender.unbounded_send(());
    }
}

/// Whether a task is sending the pending pins.
static SENDING: AtomicBool = AtomicBool::new(false);

/// Clears [`SENDING`] when the task sending pins ends, finished or cancelled.
struct Sending;

impl Drop for Sending {
    fn drop(&mut self) {
        SENDING.store(false, Ordering::Relaxed);
    }
}

/// Starts a task that sends `blob` the pending pins, unless one is running.
fn send_pins(store: &'static Store) {
    if SENDING.swap(true, Ordering::Relaxed) {
        return;
    }
    drop(wit_bindgen::spawn_local(async move {
        let _sending = Sending;
        let mut failures: u32 = 0;
        loop {
            match send_round(store).await {
                Ok(false) => return,
                Ok(true) => failures = 0,
                Err(_) => {
                    failures = failures.saturating_add(1);
                    monotonic_clock::wait_for(backoff(failures)).await;
                }
            }
        }
    }));
}

/// Sends `blob` the pins pending now and records them as sent; returns whether any were.
async fn send_round(store: &Store) -> Result<bool> {
    let pending = store.pins()?;
    if pending.is_empty() {
        return Ok(false);
    }
    if !pending.pin.is_empty() {
        WORLD.send(&pins::Request::Pin(pending.pin.clone())).await?;
    }
    if !pending.unpin.is_empty() {
        WORLD.send(&pins::Request::Unpin(pending.unpin.clone())).await?;
    }
    store.settle(&pending)?;
    Ok(true)
}
