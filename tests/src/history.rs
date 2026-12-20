//! [`History`]: conditional appends to shared keys from several sites at once, as a ledger appends
//! from a site, each recorded with the times it was called and answered, and checked against the
//! order the database stores ([`breaches`]).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use rand::rngs::StdRng;
use rand::{RngExt as _, SeedableRng as _};
use schema::database::{Database as _, Expected, Offset, Put, Record};
use schema::{TopicName, Transient as _};
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;

use crate::faults::{Appender, Counts, Reached};

/// The keys that every appender of a history writes.
const KEYS: [&str; 3] = ["a", "b", "c"];

/// How long an appender waits between two appends, in milliseconds.
const BETWEEN: std::ops::Range<u64> = 50..250;

/// How an append ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// The database acknowledged it at the offset.
    Appended(Offset),
    /// The database refused it: its condition did not hold, or it was refused for good. It is
    /// never stored.
    Refused,
    /// It failed transiently, or it had no answer when the history stopped: it is stored at most
    /// once.
    Unknown,
}

/// A conditional append of one put, with the times it was called and answered.
#[derive(Debug, Clone)]
pub(crate) struct Call {
    /// The put's value, which no other call appends.
    value: Vec<u8>,
    key: &'static str,
    expected: Expected,
    called: Instant,
    /// When it was answered, or `None` if it had no answer when the history stopped.
    answered: Option<Instant>,
    outcome: Outcome,
}

/// Conditional appends to the keys of one topic from several sites at once. Each site expects
/// each key's newest offset as it last learned it, from its own acknowledged appends and from each
/// conflict.
pub struct History {
    topic: TopicName,
    calls: Arc<Mutex<Vec<Call>>>,
    _appending: Vec<AbortOnDropHandle<()>>,
}

impl fmt::Debug for History {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("History")
            .field("topic", &self.topic)
            .field("calls", &self.calls.lock().len())
            .finish_non_exhaustive()
    }
}

impl History {
    /// Starts appending to `topic` as each of `appenders`, each drawing its choices from `seed`,
    /// and counts each append in flight and each failed one in `counts`.
    pub(crate) fn start(
        topic: &TopicName,
        appenders: Vec<Appender>,
        seed: u64,
        counts: Arc<Counts>,
    ) -> History {
        let calls: Arc<Mutex<Vec<Call>>> = Arc::default();
        let appending = appenders.into_iter().enumerate().map(|(index, appender)| {
            let (topic, calls) = (topic.clone(), Arc::clone(&calls));
            let random = StdRng::seed_from_u64(seed ^ 0x6869_7374_6f72_7900 ^ index as u64);
            let appending = append(topic, appender, index, random, (calls, Arc::clone(&counts)));
            AbortOnDropHandle::new(tokio::spawn(appending))
        });
        let appending = appending.collect();
        History {
            topic: topic.clone(),
            calls,
            _appending: appending,
        }
    }

    /// Returns the topic the history appends to.
    pub(crate) fn topic(&self) -> &TopicName {
        &self.topic
    }

    /// Stops appending, and returns each call, in the order it was called.
    pub(crate) fn stop(self) -> Vec<Call> {
        let History {
            calls, _appending, ..
        } = self;
        drop(_appending);
        calls.lock().clone()
    }
}

/// Appends to `topic` as `appender`, the history's appender `index`, until it is aborted,
/// recording each call in `calls` and counting each append in flight and each failed one in
/// `counts`. It waits a time drawn from `random` before each append, and appends to a key drawn
/// from it.
async fn append(
    topic: TopicName,
    (author, database): Appender,
    index: usize,
    mut random: StdRng,
    (calls, counts): (Arc<Mutex<Vec<Call>>>, Arc<Counts>),
) {
    let mut known: BTreeMap<&str, Offset> = BTreeMap::new();
    for count in 0..u64::MAX {
        let wait = random.random_range(BETWEEN);
        tokio::time::sleep(Duration::from_millis(wait)).await;
        let Some(database) = database() else {
            continue;
        };
        let database = database.client(author.clone());
        let key = KEYS[random.random_range(0..KEYS.len())];
        let expected = Expected::of(known.get(key).copied());
        let value = format!("{index}-{count}").into_bytes();
        let put = Put {
            topic: topic.clone(),
            key: Some(key.to_owned()),
            value: Some(value.clone()),
            body: None,
            expected: Some(expected),
        };
        let call = {
            let mut calls = calls.lock();
            calls.push(Call {
                value,
                key,
                expected,
                called: Instant::now(),
                answered: None,
                outcome: Outcome::Unknown,
            });
            calls.len() - 1
        };
        let appended = {
            let _in_flight = counts.append();
            database.append(vec![put]).await
        };
        if appended.is_err() {
            counts.reach(Reached::AppendFailed);
        }
        let outcome = match appended {
            Ok(Ok(offset)) => {
                known.insert(key, offset);
                Outcome::Appended(offset)
            }
            Ok(Err(conflict)) => {
                match conflict.newest {
                    Some(newest) => known.insert(key, newest),
                    None => known.remove(key),
                };
                Outcome::Refused
            }
            Err(error) if error.is_transient() => Outcome::Unknown,
            Err(_) => Outcome::Refused,
        };
        let mut calls = calls.lock();
        calls[call].answered = Some(Instant::now());
        calls[call].outcome = outcome;
    }
}

/// Returns each way `records`, the events of a history's topic in order, break the history of
/// `calls`: an acknowledged append not stored once at its offset, a refused append stored, an
/// append stored twice, an event stored at or before one acknowledged before it was called, or an
/// event whose condition does not match its key's previous event.
pub(crate) fn breaches(records: &[Record], calls: &[Call]) -> Vec<String> {
    let mut breaches = Vec::new();
    let mut stored: BTreeMap<&[u8], Vec<Offset>> = BTreeMap::new();
    for record in records {
        let value = record.value.as_deref().unwrap_or_default();
        stored.entry(value).or_default().push(record.offset);
    }
    let by_value: BTreeMap<&[u8], &Call> = (calls.iter())
        .map(|call| (call.value.as_slice(), call))
        .collect();
    for call in calls {
        let offsets = stored
            .get(call.value.as_slice())
            .cloned()
            .unwrap_or_default();
        let value = String::from_utf8_lossy(&call.value);
        match call.outcome {
            Outcome::Appended(offset) if offsets != [offset] => breaches.push(format!(
                "`{value}` was acknowledged at {offset:?} and is stored at {offsets:?}"
            )),
            Outcome::Refused if !offsets.is_empty() => {
                breaches.push(format!(
                    "`{value}` was refused and is stored at {offsets:?}"
                ));
            }
            Outcome::Unknown if offsets.len() > 1 => {
                breaches.push(format!("`{value}` is stored at {offsets:?}"));
            }
            _ => {}
        }
    }
    let acknowledged = calls.iter().filter_map(|call| match call.outcome {
        Outcome::Appended(offset) => Some((call.answered?, offset, call)),
        _ => None,
    });
    for (answered, offset, before) in acknowledged {
        let later = calls.iter().filter(|call| call.called > answered);
        for call in later {
            let at = stored.get(call.value.as_slice()).and_then(|at| at.first());
            if let Some(at) = at.filter(|at| **at <= offset) {
                breaches.push(format!(
                    "`{}` is stored at {at:?}, before `{}` at {offset:?}, which was acknowledged \
                     before it was called",
                    String::from_utf8_lossy(&call.value),
                    String::from_utf8_lossy(&before.value),
                ));
            }
        }
    }
    let mut newest: BTreeMap<Option<&str>, Option<Offset>> = BTreeMap::new();
    for record in records {
        let previous = newest.insert(
            record.key.as_deref(),
            record.value.is_some().then_some(record.offset),
        );
        let value = record.value.as_deref().unwrap_or_default();
        let Some(call) = by_value.get(value) else {
            breaches.push(format!("{:?} is no call's append", record.offset));
            continue;
        };
        let previous = previous.flatten();
        if call.key != record.key.as_deref().unwrap_or_default()
            || call.expected != Expected::of(previous)
        {
            breaches.push(format!(
                "`{}` at {:?} expects {:?} of `{}`, whose previous event is at {previous:?}",
                String::from_utf8_lossy(&call.value),
                record.offset,
                call.expected,
                call.key,
            ));
        }
    }
    breaches
}
