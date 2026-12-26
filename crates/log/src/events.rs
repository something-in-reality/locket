//! The events, in memory.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use jiff::{Timestamp, Unit};
use locket_core::{
    AppendError, Author, Batch, Call, Digest, Encoded, Event, Input, Key, Page, Position,
};
use serde::{Deserialize, Serialize};

/// The number of events after which a page ends.
const PAGE: usize = 1000;

/// An event, and the batch that it was appended with.
#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    batch: u128,
    event: Event,
}

/// Successive events, as they are stored.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct File {
    /// A random number that identifies the process that has written the file.
    pub(crate) writer: u128,
    /// The position of the last event, which may not be kept.
    pub(crate) position: Position,
    entries: Vec<Entry>,
}

/// The events that are kept, and the blobs in the storage.
#[derive(Default)]
pub(crate) struct Events {
    /// The events in the order of their positions.
    entries: VecDeque<Entry>,
    /// The position of the current event of each key.
    current: BTreeMap<Key, Position>,
    /// The position of the last event, which may not be kept.
    pub(crate) position: Position,
    pub(crate) blobs: BTreeSet<Digest>,
    /// The size in bytes of the events that are not durable.
    pub(crate) pending: usize,
}

impl Events {
    /// Adds the events of the next file.
    pub(crate) fn extend(&mut self, file: File) {
        file.entries.into_iter().for_each(|entry| self.push(entry));
        self.position = self.position.max(file.position);
    }

    fn push(&mut self, entry: Entry) {
        let Event { key, value, position, .. } = &entry.event;
        if value.is_some() {
            self.current.insert(key.clone(), *position);
        } else {
            self.current.remove(key);
        }
        self.position = *position;
        self.entries.push_back(entry);
    }

    /// Returns the number of the entries up to a position.
    fn count(&self, position: Position) -> usize {
        self.entries.partition_point(|entry| entry.event.position <= position)
    }

    /// Returns a file with the events after a position, up to and including `last`.
    pub(crate) fn file(&self, after: Position, last: Position) -> File {
        let entries = self.entries.range(self.count(after)..self.count(last)).cloned().collect();
        File { writer: 0, position: last, entries }
    }

    /// Returns the current events whose keys start with one of `prefixes`.
    pub(crate) fn current(&self, prefixes: &[Key]) -> Page {
        let selected = prefixes.iter().flat_map(|prefix| {
            // The keys that begin with the text of the prefix, such as `a-b` for `a`.
            let keys = prefix.clone()..=format!("{prefix}{}", char::MAX).into();
            self.current.range(keys).filter(|(key, _)| key.starts_with(prefix))
        });
        let positions: BTreeSet<_> = selected.map(|(_, position)| *position).collect();
        let event = |position| self.entries[self.count(position) - 1].event.clone();
        Page { events: positions.into_iter().map(event).collect(), position: self.position }
    }

    /// Returns the first events after `after` whose keys start with one of `prefixes`.
    pub(crate) fn following(&self, prefixes: &[Key], after: Position) -> Page {
        let events = self.entries.range(self.count(after)..).map(|entry| &entry.event);
        let events = events.filter(|it| prefixes.iter().any(|prefix| it.key.starts_with(prefix)));
        let events: Vec<_> = events.take(PAGE).cloned().collect();
        let position = events.get(PAGE - 1).map_or(self.position, |event| event.position);
        Page { events, position }
    }

    /// Orders the events of `batch`.
    pub(crate) fn append(
        &mut self,
        batch: &Batch,
        author: &Author,
    ) -> Result<Position, AppendError> {
        let mut later = self.entries.range(self.count(batch.after)..);
        if let Some(entry) = later.clone().rfind(|entry| entry.batch == batch.id) {
            return Ok(entry.event.position);
        }
        // r[log.conflict]
        let conflict = later.find(|Entry { event: Event { key, .. }, .. }| {
            batch.events.contains_key(key) || batch.reads.iter().any(|it| key.starts_with(it))
        });
        if let Some(entry) = conflict {
            return Err(AppendError::Conflict(entry.event.key.clone()));
        }
        let referenced = batch.events.values().flatten().flat_map(Encoded::blobs);
        let mut referenced = referenced.chain(request(batch.call.as_ref()));
        if let Some(missing) = referenced.find(|blob| !self.blobs.contains(blob)) {
            return Err(AppendError::MissingBlob(*missing));
        }
        // The encoding of an event has the time in milliseconds.
        let time = Timestamp::now().round(Unit::Millisecond).expect("the time is in the range");
        for (key, value) in batch.events.clone() {
            let size = key.id().len() + value.as_ref().map_or(0, |value| value.bytes().len());
            self.pending += size_of::<Entry>() + size;
            let position = (u64::from(self.position) + 1).into();
            let event = Event { key, value, position, time, author: author.clone() };
            self.push(Entry { batch: batch.id, event });
        }
        Ok(self.position)
    }

    // r[log.retention]
    /// Drops the events that have not been live since `start`, and the blobs in `old` that none of the
    /// others references. Returns these blobs.
    ///
    /// An event is live while it is current, or is named by the call of a current event.
    pub(crate) fn expire(&mut self, start: Timestamp, mut old: Vec<Digest>) -> Vec<Digest> {
        let (mut superseded, mut kept) = (HashMap::new(), BTreeSet::new());
        let mut referenced = BTreeSet::<Digest>::new();
        // A call names earlier events than its own.
        for Entry { event, .. } in self.entries.iter().rev() {
            let next = superseded.insert(&event.key, event.time);
            let end = if event.value.is_some() { next } else { Some(event.time) };
            let call = if let Author::App(call, _) = &event.author { Some(call) } else { None };
            if end.is_none_or(|end| end > start) {
                kept.insert(event.position);
                kept.extend(call.map(|call| call.configuration));
                if let Some(Call { input: Input::Event(position), .. }) = call {
                    kept.insert(*position);
                }
            }
            if kept.contains(&event.position) {
                referenced.extend(event.value.iter().flat_map(Encoded::blobs).chain(request(call)));
            }
        }
        self.entries.retain(|entry| kept.contains(&entry.event.position));
        old.retain(|blob| !referenced.contains(blob));
        self.blobs.retain(|blob| !old.contains(blob));
        old
    }
}

/// Returns the blob with the web request that a call answers.
fn request(call: Option<&Call>) -> Option<&Digest> {
    if let Input::Request(digest) = &call?.input { Some(digest) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(contents: &str) -> Digest {
        blake3::hash(contents.as_bytes()).into()
    }

    /// Returns the time a number of days after the first event.
    fn day(day: i64) -> Timestamp {
        Timestamp::from_second(day * 24 * 60 * 60).unwrap()
    }

    // r[log.retention]
    #[test]
    fn an_event_is_kept_after_it_was_live() {
        // The day, the key, and the blob that the value references, or a removal.
        let history = [
            (1, "a", Some("superseded long ago")),
            (2, "b", Some("superseded lately")),
            (3, "c", Some("removed long ago")),
            (4, "d", Some("removed lately")),
            (5, "a", Some("current")),
            (6, "c", None),
            (50, "b", Some("current too")),
            (51, "d", None),
        ];
        let mut events = Events::default();
        for (position, (time, key, blob)) in (1..).zip(history) {
            let value = blob.map(|it| Encoded::new(&digest(it)));
            let (position, time, author) = (Position::from(position), day(time), Author::Locket);
            events.push(Entry {
                batch: 0,
                event: Event { key: key.into(), value, position, time, author },
            });
        }
        let old = [
            "superseded long ago",
            "superseded lately",
            "removed long ago",
            "removed lately",
            "current",
        ];
        let old: Vec<_> = old.into_iter().chain(["unused"]).map(digest).collect();
        events.blobs.extend(&old);
        let kept = |events: &Events| -> Vec<u64> {
            events.entries.iter().map(|entry| entry.event.position.into()).collect()
        };

        let expired: BTreeSet<_> = events.expire(day(30), old).into_iter().collect();
        assert_eq!(kept(&events), [2, 4, 5, 7, 8]);
        assert_eq!(
            expired,
            ["superseded long ago", "removed long ago", "unused"].map(digest).into()
        );

        events.expire(day(60), Vec::new());
        assert_eq!(kept(&events), [5, 7]);
        // Positions are not used again.
        assert_eq!(events.current(&[Key::ALL]).position, 8.into());
        assert_eq!(events.current(&["d".into()]).events, []);
    }

    // r[log.retention]
    #[test]
    fn what_a_call_names_is_kept_with_its_event() {
        let call = |input| {
            let call = Call { app: "shop".parse().unwrap(), configuration: 3.into(), input };
            Author::App(call, "server".parse().unwrap())
        };
        let history = [
            (1, "order", Author::Locket),
            (2, "stock", call(Input::Event(1.into()))),
            (3, "configuration", Author::Locket),
            (4, "sale", call(Input::Event(2.into()))),
            (5, "visits", call(Input::Request(digest("request")))),
            (10, "order", Author::Locket),
            (10, "stock", Author::Locket),
            (10, "configuration", Author::Locket),
            (51, "sale", Author::Locket),
            (51, "visits", Author::Locket),
        ];
        let mut events = Events::default();
        events.blobs.insert(digest("request"));
        let add = |events: &mut Events, range: std::ops::Range<usize>| {
            for (position, (time, key, author)) in
                (1..).zip(&history).skip(range.start).take(range.len())
            {
                let value = Some(Encoded::new(&0));
                let (position, time) = (Position::from(position), day(*time));
                let event =
                    Event { key: (*key).into(), value, position, time, author: author.clone() };
                events.push(Entry { batch: 0, event });
            }
        };
        let kept = |events: &Events| -> Vec<u64> {
            events.entries.iter().map(|entry| entry.event.position.into()).collect()
        };

        add(&mut events, 0..8);
        // The input of the call of `stock` is only named by an event that is not current.
        assert_eq!(events.expire(day(50), vec![digest("request")]), []);
        assert_eq!(kept(&events), [2, 3, 4, 5, 6, 7, 8]);

        add(&mut events, 8..10);
        assert_eq!(events.expire(day(60), vec![digest("request")]), [digest("request")]);
        assert_eq!(kept(&events), [6, 7, 8, 9, 10]);
    }
}
