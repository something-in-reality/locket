//! `log`: the ordered record of events.
//!
//! One totally ordered store of events, in redb in the directory `/state`. A topic's three
//! imports are routed here: the topic is the package of the import a request was sent on, and
//! the interface decides the request's wire type. The module `store` answers each operation in
//! one transaction; this one decodes the request, waits where an operation waits, wakes the
//! requests waiting on a topic when it is appended to, has the blobs of an append held, and
//! stamps the log's time.
//!
//! The instance serves its requests concurrently on one thread. A transaction is opened,
//! written and committed with no `.await` between, so the requests interleave only between
//! transactions.

mod store;

use std::collections::BTreeMap;
use std::path::Path;
use std::pin::pin;
use std::sync::{Mutex, OnceLock, PoisonError};

use futures::StreamExt as _;
use futures::channel::mpsc;
use futures::future;
use locket::log::{
    Append, Commit, Consumer, DeadLetter, Get, List, Named, Poll, Producer, Range, Reader,
};
use locket::{Event as _, Import, Interface, Principal, Result, blob, decode, respond};
use wasip3::clocks::{monotonic_clock, system_clock};

use crate::store::{Outcome, Store};

locket::component! {
    "locket:log/handler" => handle,
}

/// The database, in the directory the grant `state` preopens.
const PATH: &str = "/state/log.redb";

/// Answers `request`, sent by `principal` on `import`.
async fn handle(principal: Principal, import: Import, request: Vec<u8>) -> Result<Vec<u8>> {
    let store = store()?;
    let topic = import.package.as_str();
    Ok(match import.interface {
        Interface::Producer => match decode(&request)? {
            Producer::Append(append) => {
                let hold = async |hash, host: &str| blob::hold(&hash, host).await;
                let appended = store.append(&principal, topic, &append, hold, now).await?;
                if appended.is_ok() {
                    notify(topic);
                }
                respond::<Append>(&appended)
            }
        },
        Interface::Reader => match decode(&request)? {
            Reader::Get(get) => respond::<Get>(&store.get(topic, &get)?),
            Reader::List(list) => respond::<List>(&store.list(topic, &list)?),
            Reader::Range(range) => {
                respond::<Range>(&waited(|| store.range(topic, &range)).await?)
            }
        },
        Interface::Consumer => match decode(&request)? {
            Consumer::Poll(poll) => {
                let began = now();
                let polled =
                    waited(|| store.poll(&principal, topic, &poll, began, now())).await?;
                respond::<Poll>(&polled)
            }
            Consumer::Commit(commit) => {
                store.commit(&principal, topic, &commit, now())?;
                if let Err(locket::Error::Reject(_)) = commit.result {
                    notify(DeadLetter::TOPIC);
                }
                respond::<Commit>(&())
            }
        },
        Interface::Client => respond::<Named>(&store.named(&decode(&request)?)?),
        Interface::Handler => {
            let reason = format!("`{}/handler` is not an import", import.package);
            return Err(locket::Error::Reject(reason));
        }
    })
}

/// Returns the store, opened at the first request.
fn store() -> Result<&'static Store> {
    static STORE: OnceLock<Store> = OnceLock::new();
    if let Some(store) = STORE.get() {
        return Ok(store);
    }
    let store = Store::open(Path::new(PATH))?;
    Ok(STORE.get_or_init(|| store))
}

/// Returns the log's time: nanoseconds since the Unix epoch, by the host's clock.
fn now() -> u64 {
    let system_clock::Instant { seconds, nanoseconds } = system_clock::now();
    u64::try_from(seconds).map_or(0, |seconds| {
        seconds.saturating_mul(1_000_000_000).saturating_add(u64::from(nanoseconds))
    })
}

/// Returns what `answer` answers, answering it again after each wait it asks for.
async fn waited<T>(answer: impl Fn() -> Result<Outcome<T>, store::Error>) -> Result<T> {
    loop {
        match answer()? {
            Outcome::Done(response) => return Ok(response),
            Outcome::Wait { topics, until } => wait(&topics, until).await,
        }
    }
}

/// The requests waiting on each topic.
static WAITING: Mutex<BTreeMap<String, Vec<mpsc::UnboundedSender<()>>>> =
    Mutex::new(BTreeMap::new());

/// Returns once one of `topics` is appended to, or at `until`, in the log's time.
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
