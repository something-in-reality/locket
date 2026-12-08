//! [`Log`]: topics in memory, each an ordered list of events. A bucket is a topic read as each
//! key's newest event; a removal is an event without a value.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

/// One record of a topic.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Event {
    /// The key, where the event has one.
    pub key: Option<String>,
    /// The value; `None` removes the key.
    pub value: Option<Vec<u8>>,
    /// The format of the value.
    pub content_type: Option<String>,
    /// Pairs the producer attached.
    pub metadata: Option<Vec<(String, String)>>,
}

impl Event {
    /// Returns the event that sets `key` to `value`.
    pub fn set(key: String, value: Vec<u8>) -> Event {
        Event {
            key: Some(key),
            value: Some(value),
            ..Event::default()
        }
    }

    /// Returns the event that removes `key`.
    pub fn remove(key: String) -> Event {
        Event {
            key: Some(key),
            ..Event::default()
        }
    }
}

/// A key's newest event: its offset, and its value (`None` where it removed the key).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub offset: u64,
    pub value: Option<Vec<u8>>,
}

/// What an append requires of its key's newest event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    /// The key has no event.
    Absent,
    /// The key's newest event is at this offset.
    At(u64),
}

impl Condition {
    /// Returns the condition that holds while `entry` is its key's newest event.
    pub fn of(entry: Option<&Entry>) -> Condition {
        entry.map_or(Condition::Absent, |entry| Condition::At(entry.offset))
    }
}

/// Why a request to the log failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The topic is not declared.
    #[error("no topic `{0}`")]
    NoSuchTopic(String),
    /// A conditional append's key has a newer event, carried here.
    #[error("the key's newest event is not the one expected")]
    Conflict(Option<Entry>),
}

/// A log in memory, shared by every clone.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<BTreeMap<String, Topic>>>);

/// A topic: its events in order, the time a request to it takes, and its length, watched.
struct Topic {
    events: Vec<Event>,
    latency: Duration,
    length: watch::Sender<u64>,
}

impl Log {
    /// Declares `topic`, each request to which takes `latency` before it is answered, as a log
    /// whose leader is that far away.
    pub fn declare(&self, topic: &str, latency: Duration) {
        let topic_state = Topic {
            events: Vec::new(),
            latency,
            length: watch::Sender::new(0),
        };
        self.topics().entry(topic.to_owned()).or_insert(topic_state);
    }

    /// Waits as long as a request to `topic` takes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoSuchTopic`] where `topic` is not declared.
    pub async fn open(&self, topic: &str) -> Result<(), Error> {
        let latency = self.with(topic, |topic| topic.latency)?;
        if !latency.is_zero() {
            tokio::time::sleep(latency).await;
        }
        Ok(())
    }

    /// Returns `key`'s newest event on `topic`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoSuchTopic`] where `topic` is not declared.
    pub async fn newest(&self, topic: &str, key: &str) -> Result<Option<Entry>, Error> {
        self.open(topic).await?;
        self.with(topic, |topic| newest(&topic.events, key))
    }

    /// Returns the keys of `topic` that have a value, in order, from the first after `after`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoSuchTopic`] where `topic` is not declared.
    pub async fn keys(&self, topic: &str, after: Option<&str>) -> Result<Vec<String>, Error> {
        self.open(topic).await?;
        self.with(topic, |topic| keys(&topic.events, after))
    }

    /// Appends `event` to `topic` where its key's newest event meets `condition`, if any; returns
    /// its offset.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoSuchTopic`] where `topic` is not declared, and [`Error::Conflict`] where
    /// `condition` does not hold.
    pub async fn append(
        &self,
        topic: &str,
        event: Event,
        condition: Option<Condition>,
    ) -> Result<u64, Error> {
        self.open(topic).await?;
        self.with(topic, |topic| {
            if let (Some(condition), Some(key)) = (condition, &event.key) {
                let entry = newest(&topic.events, key);
                if Condition::of(entry.as_ref()) != condition {
                    return Err(Error::Conflict(entry));
                }
            }
            topic.events.push(event);
            let length = topic.events.len() as u64;
            topic.length.send_replace(length);
            Ok(length - 1)
        })?
    }

    /// Returns the event of `topic` at `offset`, once there is one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoSuchTopic`] where `topic` is not declared.
    pub async fn event(&self, topic: &str, offset: u64) -> Result<Event, Error> {
        self.open(topic).await?;
        let mut length = self.with(topic, |topic| topic.length.subscribe())?;
        length
            .wait_for(|length| *length > offset)
            .await
            .expect("a declared topic is never dropped");
        self.with(topic, |topic| topic.events[offset as usize].clone())
    }

    fn topics(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Topic>> {
        self.0.lock().expect("the log's lock is not poisoned")
    }

    fn with<R>(&self, topic: &str, f: impl FnOnce(&mut Topic) -> R) -> Result<R, Error> {
        let mut topics = self.topics();
        let state = topics
            .get_mut(topic)
            .ok_or_else(|| Error::NoSuchTopic(topic.to_owned()))?;
        Ok(f(state))
    }
}

/// Returns `key`'s newest event of `events`.
fn newest(events: &[Event], key: &str) -> Option<Entry> {
    let offset = events
        .iter()
        .rposition(|event| event.key.as_deref() == Some(key))?;
    Some(Entry {
        offset: offset as u64,
        value: events[offset].value.clone(),
    })
}

/// Returns the keys of `events` whose newest event has a value, in order, from the first after
/// `after`.
fn keys(events: &[Event], after: Option<&str>) -> Vec<String> {
    let mut values = BTreeMap::new();
    for event in events {
        if let Some(key) = &event.key {
            values.insert(key.as_str(), event.value.is_some());
        }
    }
    values
        .into_iter()
        .filter(|(key, value)| *value && after.is_none_or(|after| *key > after))
        .map(|(key, _)| key.to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replay() -> Vec<Event> {
        vec![
            Event::set("a".into(), b"1".to_vec()),
            Event::set("b".into(), b"2".to_vec()),
            Event::set("a".into(), b"3".to_vec()),
            Event::remove("b".into()),
            Event::set("c".into(), b"4".to_vec()),
        ]
    }

    #[test]
    fn a_keys_value_is_its_newest_event() {
        let events = replay();
        let entry = |offset, value: Option<&[u8]>| {
            Some(Entry {
                offset,
                value: value.map(<[u8]>::to_vec),
            })
        };
        assert_eq!(newest(&events, "a"), entry(2, Some(b"3")));
        assert_eq!(newest(&events, "b"), entry(3, None));
        assert_eq!(newest(&events, "d"), None);
        assert_eq!(keys(&events, None), ["a", "c"]);
        assert_eq!(keys(&events, Some("a")), ["c"]);
    }

    #[tokio::test]
    async fn a_conditional_append_holds_only_against_the_newest_event() {
        let log = Log::default();
        log.declare("t", Duration::ZERO);
        let first = log
            .append(
                "t",
                Event::set("k".into(), b"1".to_vec()),
                Some(Condition::Absent),
            )
            .await
            .expect("absent");
        assert!(matches!(
            log.append(
                "t",
                Event::set("k".into(), b"2".to_vec()),
                Some(Condition::Absent)
            )
            .await,
            Err(Error::Conflict(Some(Entry { offset: 0, .. })))
        ));
        log.append(
            "t",
            Event::set("k".into(), b"2".to_vec()),
            Some(Condition::At(first)),
        )
        .await
        .expect("at the newest");
        assert!(matches!(
            log.append("t", Event::remove("k".into()), Some(Condition::At(first)))
                .await,
            Err(Error::Conflict(Some(Entry { offset: 1, .. })))
        ));
    }
}
