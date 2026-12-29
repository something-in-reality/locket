//! The log, as a state machine.
//!
//! [`Log`] orders the events of batches, and decides what is written to the storage and when, which
//! events are durable, and what is deleted. Its caller performs each decision and reports the
//! outcome. Time is an argument: `now` is a monotonic clock, and `time` is the time of day. Both are in
//! milliseconds.
//!
//! # Storage
//!
//! The storage contains [`File`]s, each under a position as its *name*. A file states which events the
//! log has in a range of positions, and takes the place of the files with a smaller name in this
//! range. There are three forms:
//!
//! | File | Name | Range |
//! |---|---|---|
//! | of a write | the first position after the durable ones | from the name on |
//! | of an opening | the first position after the durable ones | the name, without an event |
//! | of a compaction | a position that an earlier write has reserved | up to and including the name |
//!
//! The files of writes and openings are created only if the name does not exist. A process begins with
//! the file of an opening, which is never deleted. It has the only name that the process before it can
//! still create, so that process does not write anymore, whenever it continues.
//!
//! # Examples
//!
//! ```
//! use std::collections::BTreeMap;
//! use locket_protocol::log::{Action, Batch, Event, File, Log};
//!
//! let mut files = BTreeMap::new();
//!
//! // Open the log: read every file, and create the next one.
//! let mut log = Log::replay(files.clone()).expect("no file is missing");
//! files.insert(log.next(), File::opening(log.next()));
//! log.opened(BTreeMap::new(), 1_766_000_000_000, 0);
//!
//! // Order an event at 1,000 ms.
//! let stock = Event {
//!     key: "stock@1/tea".into(),
//!     is_removal: false,
//!     events: Vec::new(),
//!     blobs: Vec::new(),
//!     size: 1,
//!     value: 5,
//! };
//! let batch = Batch { id: 7, after: log.position(), reads: Vec::new(), events: vec![stock] };
//! let position = log.append(batch, 1_766_000_001_000, 1_000).expect("there is no conflict");
//! assert!(!log.is_durable(position));
//!
//! // Write it 3 ms later.
//! assert!(matches!(log.poll(1_000), Action::Wait(1_003)));
//! let Action::Create(name, file) = log.poll(1_003) else { panic!("there is an event to write") };
//! files.insert(name, file);
//! log.created();
//! assert!(log.is_durable(position));
//! ```

use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
};

use crate::{Key, Position};

/// The time between the first event that is not durable and the write that contains it.
const WRITE_DELAY: u64 = 3;

/// The time between the starts of two writes.
const WRITE_INTERVAL: u64 = 250;

/// The time without a write after which the log looks whether it was replaced.
const IDLE: u64 = 60 * 1000;

/// The size of the largest value.
const VALUE: usize = 1 << 20;

/// The size of the largest write, and of the largest batch.
const WRITE: usize = 8 << 20;

/// The size of the events that are not durable, above which no batch is appended.
const PENDING: usize = 16 << 20;

/// The size at which a file of a compaction ends.
const PART: usize = 64 << 20;

/// The size that the files of writes have at least when they are compacted.
const COMPACTION: usize = 64 << 20;

/// What a file adds to its size, since reading it takes a request.
const REQUEST: usize = 64 << 10;

/// The time that an event and a blob are kept after nothing current refers to them.
const RETENTION: u64 = 30 * 24 * 60 * 60 * 1000;

/// The number of events after which a page ends.
const PAGE: usize = 1000;

/// The digest of a blob.
pub type Digest = [u8; 32];

/// An event that a caller appends, with a value that the log does not interpret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event<V> {
    /// The name of the value.
    pub key: Key,
    /// Whether the event removes the key.
    pub is_removal: bool,
    /// The events that the call of this event names: its input and its configuration.
    pub events: Vec<Position>,
    /// The blobs that the value and the call reference.
    pub blobs: Vec<Digest>,
    /// The size in bytes.
    pub size: usize,
    /// The value and the author.
    pub value: V,
}

/// An event with its place in the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ordered<V> {
    /// The place of the event.
    pub position: Position,
    /// The time at which it was ordered.
    pub time: u64,
    /// The time from which it is not current, because it was superseded or is a removal.
    pub end: Option<u64>,
    /// The batch that it was appended with.
    pub batch: u128,
    /// The event.
    pub event: Event<V>,
}

/// Events that are appended together, computed from the log as it was at a position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch<V> {
    /// Identifies the batch.
    pub id: u128,
    /// The position up to which the log had been read.
    pub after: Position,
    /// The keys and prefixes that the events depend on.
    pub reads: Vec<Key>,
    /// The events, each with another key.
    pub events: Vec<Event<V>>,
}

/// The reason why a batch is not appended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rejection {
    /// The key has an event after the position from which the batch was computed.
    Conflict(Key),
    /// The storage does not have a blob that the batch references.
    MissingBlob(Digest),
    /// The value of the key is larger than 1 MiB, or the batch up to it is larger than 8 MiB.
    TooLarge(Key),
}

/// Events in the order of their positions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page<V> {
    /// The events.
    pub events: Vec<Ordered<V>>,
    /// The position up to which the log has been read.
    pub position: Position,
}

/// All events that the log has in a range of positions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File<V> {
    /// The first position of the range.
    pub first: Position,
    /// The last position of the range.
    pub last: Position,
    /// The events in the order of their positions.
    pub events: Vec<Ordered<V>>,
}

impl<V> File<V> {
    /// Returns the first file of a process.
    #[must_use]
    pub fn opening(name: Position) -> Self {
        Self { first: name, last: name, events: Vec::new() }
    }

    /// Returns the size of the events.
    fn size(&self) -> usize {
        let mut size = 0;
        for event in &self.events {
            size += event.event.size;
        }
        size
    }
}

/// What the caller does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action<V> {
    /// Wait until `now` has this value, or a batch is appended.
    Wait(u64),
    /// Create a file, and call [`Log::created`], or [`Log::exists`] if the name exists.
    Create(Position, File<V>),
    /// Read the file with this name, and call [`Log::exists`] if there is one.
    Look(Position),
    /// End, since another process has opened the log.
    Close,
}

/// A file in the storage that can be deleted once it is compacted.
#[derive(Clone, Debug)]
struct Stored {
    name: Position,
    size: usize,
    is_compacted: bool,
}

/// A write that has started.
#[derive(Clone, Debug)]
struct Write {
    name: Position,
    last: Position,
    size: usize,
}

/// The files that a compaction has not written yet.
#[derive(Clone, Debug)]
struct Compaction {
    /// The name of the first file.
    start: Position,
    /// The name of the next file.
    name: Position,
    /// The last position of the previous file.
    after: Position,
    /// The last position of the last file.
    last: Position,
}

/// The log, for the one process that has opened it.
#[derive(Clone, Debug)]
pub struct Log<V> {
    /// The events that are kept, in the order of their positions.
    events: Vec<Ordered<V>>,
    /// The position of the current event of each key.
    current: BTreeMap<Key, Position>,
    /// The blobs in the storage, with the time at which each was stored.
    blobs: BTreeMap<Digest, u64>,
    /// The last position that is taken.
    position: Position,
    /// The last position of the last file that is stored.
    durable: Position,
    /// The size of the events that are not durable.
    pending: usize,
    /// The time by the storage when it was last known. No later event has an earlier time.
    time: u64,
    /// The value of `now` before which no write starts.
    write_at: u64,
    write: Option<Write>,
    files: Vec<Stored>,
    compaction: Option<Compaction>,
    is_replaced: bool,
}

/// Opening the log.
impl<V> Log<V> {
    /// Returns the log that `files` contain, by their names.
    ///
    /// The caller then creates the file [`opening`](File::opening) with the name [`next`](Self::next),
    /// lists the files again, and calls [`opened`](Self::opened). The process that had opened the log
    /// before can write and compact it until then. So the caller begins again if a file does not exist
    /// anymore when it is read, if the name exists, or if the second list differs from the first by
    /// more than the opening.
    ///
    /// # Errors
    ///
    /// Returns a position that no file contains. If the storage still has the same files when the
    /// caller begins again, one of them is lost.
    pub fn replay(files: BTreeMap<Position, File<V>>) -> Result<Self, Position> {
        let mut ranges = BTreeMap::new();
        for file in files.values() {
            let last = ranges.entry(file.first).or_insert(file.last);
            *last = file.last.max(*last);
        }
        let mut position = Position::default();
        for (first, last) in ranges {
            if first > position.next() {
                return Err(position.next());
            }
            position = position.max(last);
        }
        let mut log = Self {
            events: Vec::new(),
            current: BTreeMap::new(),
            blobs: BTreeMap::new(),
            position,
            durable: position,
            pending: 0,
            time: 0,
            write_at: 0,
            write: None,
            files: Vec::new(),
            compaction: None,
            is_replaced: false,
        };
        let mut events = BTreeMap::new();
        for (name, file) in files {
            let is_compacted = file.first < name;
            if is_compacted {
                events.retain(|position, _| *position < file.first || *position > file.last);
            }
            if is_compacted || !file.events.is_empty() {
                log.files.push(Stored { name, size: file.size(), is_compacted });
            }
            for event in file.events {
                events.insert(event.position, event);
            }
        }
        for event in events.into_values() {
            log.push(event);
        }
        Ok(log)
    }

    /// Starts the log, after the file of the opening was created at `time` by the storage.
    ///
    /// `blobs` are those in the storage, with the times at which they were stored.
    pub fn opened(&mut self, blobs: BTreeMap<Digest, u64>, time: u64, now: u64) {
        self.position = self.next();
        self.durable = self.position;
        self.blobs = blobs;
        self.time = time;
        self.write_at = now;
    }

    /// Returns the name of the next file.
    #[must_use]
    pub fn next(&self) -> Position {
        self.durable.next()
    }

    /// Adds an event, which supersedes that of its key.
    fn push(&mut self, event: Ordered<V>) {
        if let Some(superseded) = self.current.remove(&event.event.key) {
            let index = self.following_index(superseded) - 1;
            self.events[index].end = Some(event.time);
        }
        if event.end.is_none() {
            self.current.insert(event.event.key.clone(), event.position);
        }
        self.events.push(event);
    }

    /// Returns the index of the first event after a position.
    fn following_index(&self, position: Position) -> usize {
        self.events.partition_point(|event| event.position <= position)
    }
}

/// Reading and appending.
impl<V: Clone> Log<V> {
    /// Returns the last position that is taken.
    #[must_use]
    pub fn position(&self) -> Position {
        self.position
    }

    // r[log.durable]
    /// Returns whether a reply can be sent that depends on the events up to `position`.
    #[must_use]
    pub fn is_durable(&self, position: Position) -> bool {
        !self.is_replaced && position <= self.durable
    }

    /// Returns the current events whose keys start with one of `prefixes`.
    #[must_use]
    pub fn current(&self, prefixes: &[Key]) -> Page<V> {
        let mut positions = BTreeSet::new();
        for prefix in prefixes {
            for (key, position) in self.current.range(prefix.clone()..) {
                if !key.starts_with(prefix) {
                    break;
                }
                positions.insert(*position);
            }
        }
        let mut events = Vec::new();
        for position in positions {
            events.push(self.events[self.following_index(position) - 1].clone());
        }
        Page { events, position: self.position }
    }

    // r[log.order]
    /// Returns the first events after `after` whose keys start with one of `prefixes`.
    #[must_use]
    pub fn following(&self, prefixes: &[Key], after: Position) -> Page<V> {
        let mut events = Vec::new();
        for event in &self.events[self.following_index(after)..] {
            if starts_with_any(&event.event.key, prefixes) {
                events.push(event.clone());
                if events.len() == PAGE {
                    return Page { events, position: event.position };
                }
            }
        }
        Page { events, position: self.position }
    }

    /// Returns whether a batch can be appended now. Otherwise, the caller waits for the next write.
    #[must_use]
    pub fn has_room(&self) -> bool {
        self.pending <= PENDING
    }

    // r[log.conflict]
    /// Orders all events of `batch`, or none, and returns the position of the last one.
    ///
    /// A batch that the log contains is not appended again. A batch without events returns the
    /// position up to which what it has read is unchanged.
    ///
    /// # Errors
    ///
    /// Returns the reason if the batch is not appended.
    pub fn append(&mut self, batch: Batch<V>, time: u64, now: u64) -> Result<Position, Rejection> {
        let later = &self.events[self.following_index(batch.after)..];
        let mut appended = None;
        for event in later {
            if event.batch == batch.id {
                appended = Some(event.position);
            }
        }
        if let Some(position) = appended {
            return Ok(position);
        }
        for event in later {
            let key = &event.event.key;
            if starts_with_any(key, &batch.reads) || publishes(&batch, key) {
                return Err(Rejection::Conflict(key.clone()));
            }
        }
        let mut size = 0;
        for event in &batch.events {
            size += event.size;
            if event.size > VALUE || size > WRITE {
                return Err(Rejection::TooLarge(event.key.clone()));
            }
            // r[log.blobs]
            for blob in &event.blobs {
                if !self.blobs.contains_key(blob) {
                    return Err(Rejection::MissingBlob(*blob));
                }
            }
        }
        if self.position == self.durable {
            self.write_at = self.write_at.max(now + WRITE_DELAY);
        }
        self.pending += size;
        let time = time.max(self.time);
        for event in batch.events {
            self.position = self.position.next();
            let end = if event.is_removal { Some(time) } else { None };
            self.push(Ordered { position: self.position, time, end, batch: batch.id, event });
        }
        Ok(self.position)
    }

    /// Adds a blob that is in the storage since `time`.
    pub fn stored(&mut self, blob: Digest, time: u64) {
        self.blobs.insert(blob, time.max(self.time));
    }
}

/// Writing.
impl<V: Clone> Log<V> {
    /// Returns what the caller does next, after it has reported the outcome of the previous action.
    ///
    /// A write contains whole batches. If it contains every event and the files of writes are as large
    /// as those of the last compaction, it also reserves the names for the next one.
    pub fn poll(&mut self, now: u64) -> Action<V> {
        if self.is_replaced {
            return Action::Close;
        }
        let name = self.next();
        if self.position == self.durable {
            let look_at = self.write_at + IDLE;
            if now < look_at {
                return Action::Wait(look_at);
            }
            self.write_at = now;
            return Action::Look(name);
        }
        if now < self.write_at {
            return Action::Wait(self.write_at);
        }
        self.write_at = now + WRITE_INTERVAL;
        let start = self.following_index(self.durable);
        let (mut end, mut size) = (start, 0);
        while end < self.events.len() {
            let (next, batch) = self.batch(end);
            if end > start && size + batch > WRITE {
                break;
            }
            (end, size) = (next, size + batch);
        }
        let events = self.events[start..end].to_vec();
        if end == self.events.len() && self.is_large(size) {
            self.reserve();
        }
        let last =
            if end == self.events.len() { self.position } else { self.events[end - 1].position };
        self.write = Some(Write { name, last, size });
        Action::Create(name, File { first: name, last, events })
    }

    /// Returns the index after the batch that begins at an index, and the size of the batch.
    fn batch(&self, start: usize) -> (usize, usize) {
        let (mut end, mut size) = (start, 0);
        while end < self.events.len() && self.events[end].batch == self.events[start].batch {
            size += self.events[end].event.size;
            end += 1;
        }
        (end, size)
    }

    /// Makes the events of the file durable that the caller has created.
    pub fn created(&mut self) {
        if let Some(Write { name, last, size }) = self.write.take() {
            self.files.push(Stored { name, size, is_compacted: false });
            self.durable = last;
            self.pending -= size;
        }
    }

    /// Decides whose file has the name that this process creates next.
    ///
    /// Only this process and an opening can create it. The answer to an earlier request can be lost,
    /// so the file is that of this process unless it is an opening.
    pub fn exists(&mut self, file: &File<V>) {
        if self.write.is_some() && !file.events.is_empty() {
            self.created();
        } else {
            self.is_replaced = true;
        }
    }
}

/// Compaction and retention.
impl<V: Clone> Log<V> {
    /// Returns whether the files of writes, with one of `size`, are as large as those of the last
    /// compaction, and no compaction is running.
    fn is_large(&self, size: usize) -> bool {
        let (mut written, mut compacted) = (size + REQUEST, COMPACTION);
        for file in &self.files {
            if file.is_compacted {
                compacted += file.size;
            } else {
                written += file.size + REQUEST;
            }
        }
        self.compaction.is_none() && written >= compacted
    }

    /// Reserves the names of a compaction of all events.
    fn reserve(&mut self) {
        let mut size = 0;
        for event in &self.events {
            size += event.event.size;
        }
        let start = self.position.next();
        // Every file but the last has the size `PART` or more.
        for _ in 0..=size / PART {
            self.position = self.position.next();
        }
        self.compaction = Some(Compaction {
            start,
            name: start,
            after: Position::default(),
            last: self.position,
        });
    }

    /// Returns whether a compaction can run: its names are reserved by a durable write.
    #[must_use]
    pub fn can_compact(&self) -> bool {
        self.compaction.as_ref().is_some_and(|it| self.is_durable(it.last))
    }

    // r[log.retention]
    /// Drops the events that are not kept, at `time` by the storage.
    ///
    /// An event is kept while it is current or is named by the call of a current event, and for 30 days
    /// after that.
    pub fn expire(&mut self, time: u64) {
        self.time = self.time.max(time);
        let start = self.time.saturating_sub(RETENTION);
        let mut named = BTreeSet::new();
        for event in &self.events {
            if is_recent(event, start) {
                named.extend(event.event.events.iter().copied());
            }
        }
        for event in mem::take(&mut self.events) {
            let is_kept = is_recent(&event, start) || named.contains(&event.position);
            if is_kept || event.position > self.durable {
                self.events.push(event);
            }
        }
    }

    /// Returns the next file of the compaction and its name, after the previous one is stored, or
    /// `None` after the last one.
    ///
    /// No other process creates a file with this name, so the caller can write it in any way.
    pub fn part(&mut self) -> Option<(Position, File<V>)> {
        let Compaction { name, after, last, .. } = self.compaction.clone()?;
        if after == last {
            return None;
        }
        let (mut events, mut size, mut end) = (Vec::new(), 0, after);
        for event in &self.events[self.following_index(after)..] {
            if event.position > last || size >= PART {
                break;
            }
            size += event.event.size;
            end = event.position;
            events.push(event.clone());
        }
        if size < PART {
            end = last;
        }
        if let Some(compaction) = &mut self.compaction {
            compaction.name = name.next();
            compaction.after = end;
        }
        self.files.push(Stored { name, size, is_compacted: true });
        Some((name, File { first: after.next(), last: end, events }))
    }

    /// Ends the compaction after its last file is stored, and returns the files that can be deleted.
    pub fn compacted(&mut self) -> Vec<Position> {
        let mut replaced = Vec::new();
        if let Some(Compaction { start, .. }) = self.compaction.take() {
            for file in mem::take(&mut self.files) {
                if file.name < start {
                    replaced.push(file.name);
                } else {
                    self.files.push(file);
                }
            }
        }
        replaced
    }

    // r[log.retention]
    /// Forgets the blobs that can be deleted, and returns them.
    ///
    /// A blob is kept while an event that is kept references it, and for 30 days after it was stored.
    /// No blob is being stored until the caller has deleted these.
    pub fn expire_blobs(&mut self) -> Vec<Digest> {
        let start = self.time.saturating_sub(RETENTION);
        let mut referenced = BTreeSet::new();
        for event in &self.events {
            referenced.extend(event.event.blobs.iter().copied());
        }
        let mut expired = Vec::new();
        for (blob, time) in &self.blobs {
            if *time < start && !referenced.contains(blob) {
                expired.push(*blob);
            }
        }
        for blob in &expired {
            self.blobs.remove(blob);
        }
        expired
    }
}

/// Returns whether `key` is one of `prefixes` or below it.
fn starts_with_any(key: &Key, prefixes: &[Key]) -> bool {
    for prefix in prefixes {
        if key.starts_with(prefix) {
            return true;
        }
    }
    false
}

/// Returns whether `batch` has an event with this key.
fn publishes<V>(batch: &Batch<V>, key: &Key) -> bool {
    for event in &batch.events {
        if event.key == *key {
            return true;
        }
    }
    false
}

/// Returns whether the event was current after `start`.
fn is_recent<V>(event: &Ordered<V>, start: u64) -> bool {
    match event.end {
        None => true,
        Some(end) => end > start,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 24 * 60 * 60 * 1000;

    /// Returns a log that has been opened, and what the storage contains.
    fn open(mut files: BTreeMap<Position, File<u64>>, time: u64) -> (Log<u64>, Files) {
        let mut log = Log::replay(files.clone()).unwrap();
        files.insert(log.next(), File::opening(log.next()));
        log.opened(BTreeMap::new(), time, 0);
        (log, files)
    }

    type Files = BTreeMap<Position, File<u64>>;

    fn event(key: &str, value: Option<u64>) -> Event<u64> {
        let value_or_zero = value.unwrap_or_default();
        Event {
            key: key.into(),
            is_removal: value.is_none(),
            events: Vec::new(),
            blobs: Vec::new(),
            size: 100,
            value: value_or_zero,
        }
    }

    /// Appends one event at a time, which reads nothing.
    fn append(log: &mut Log<u64>, event: Event<u64>, time: u64) -> Position {
        let id = u128::from(u64::from(log.position()));
        let batch = Batch { id, after: log.position(), reads: Vec::new(), events: vec![event] };
        log.append(batch, time, 0).unwrap()
    }

    /// Writes every event that is not durable.
    fn write(log: &mut Log<u64>, files: &mut Files, mut now: u64) -> u64 {
        while !log.is_durable(log.position()) {
            match log.poll(now) {
                Action::Wait(until) => now = until,
                Action::Create(name, file) => {
                    assert!(files.insert(name, file).is_none());
                    log.created();
                }
                action => panic!("{action:?}"),
            }
        }
        now
    }

    /// Compacts the log at once.
    fn compact(log: &mut Log<u64>, files: &mut Files, time: u64) {
        log.reserve();
        log.durable = log.position;
        // The names are reserved by the last file.
        files.last_entry().unwrap().get_mut().last = log.position;
        log.expire(time);
        while let Some((name, file)) = log.part() {
            assert!(files.insert(name, file).is_none());
        }
        for name in log.compacted() {
            files.remove(&name);
        }
    }

    fn values(page: &Page<u64>) -> Vec<(String, u64)> {
        page.events.iter().map(|it| (it.event.key.to_string(), it.event.value)).collect()
    }

    // r[log.retention]
    #[test]
    fn an_event_is_kept_after_it_was_current() {
        let (mut log, mut files) = open(BTreeMap::new(), 0);
        // The day, the key, and the value or a removal.
        let history = [
            (1, "a", Some(1)),
            (2, "b", Some(2)),
            (3, "c", Some(3)),
            (4, "d", Some(4)),
            (5, "a", Some(5)),
            (6, "c", None),
            (50, "b", Some(7)),
            (51, "d", None),
        ];
        let mut blobs = BTreeMap::new();
        for (index, (day, key, value)) in (1..).zip(history) {
            blobs.insert([index; 32], 0);
            let event = Event { blobs: vec![[index; 32]], ..event(key, value) };
            log.blobs.clone_from(&blobs);
            append(&mut log, event, day * DAY);
        }
        write(&mut log, &mut files, 0);
        let indices = |log: &Log<u64>| -> Vec<_> {
            log.events.iter().map(|event| event.event.blobs[0][0]).collect()
        };

        compact(&mut log, &mut files, 60 * DAY);
        assert_eq!(indices(&log), [2, 4, 5, 7, 8]);
        assert_eq!(log.expire_blobs(), [[1; 32], [3; 32], [6; 32]]);
        compact(&mut log, &mut files, 90 * DAY);
        assert_eq!(indices(&log), [5, 7]);
        assert_eq!(indices(&Log::replay(files).unwrap()), [5, 7]);
    }

    // r[log.retention]
    #[test]
    fn what_a_call_names_is_kept_and_does_not_become_current() {
        let (mut log, mut files) = open(BTreeMap::new(), 0);
        let order = append(&mut log, event("order", Some(1)), DAY);
        let stock = Event { events: vec![order], ..event("stock", Some(2)) };
        let stock = append(&mut log, stock, DAY);
        append(&mut log, Event { events: vec![stock], ..event("sale", Some(3)) }, DAY);
        append(&mut log, event("order", None), 2 * DAY);
        write(&mut log, &mut files, 0);

        compact(&mut log, &mut files, 60 * DAY);
        let start = Position::default();
        let kept = [("order".into(), 1), ("stock".into(), 2), ("sale".into(), 3)];
        assert_eq!(values(&log.following(&[Key::ALL], start)), kept);
        let (mut log, mut files) = open(files, 60 * DAY);
        assert_eq!(values(&log.following(&[Key::ALL], start)), kept);
        assert_eq!(values(&log.current(&[Key::ALL])), kept[1..]);

        append(&mut log, event("stock", Some(4)), 61 * DAY);
        write(&mut log, &mut files, 0);
        compact(&mut log, &mut files, 80 * DAY);
        assert_eq!(log.events.len(), 4);
        // The event `order` is only named by an event that is not current.
        compact(&mut log, &mut files, 100 * DAY);
        let kept = [("stock".into(), 2), ("sale".into(), 3), ("stock".into(), 4)];
        assert_eq!(values(&log.following(&[Key::ALL], start)), kept);
    }

    #[test]
    fn a_write_starts_after_3_ms_and_every_250_ms() {
        let (mut log, _) = open(BTreeMap::new(), 0);
        let mut starts = Vec::new();
        // One event every 10 ms for a second, then a pause.
        for now in 0..3000 {
            if now < 1000 && now % 10 == 0 || now == 2500 {
                let batch = Batch {
                    id: now.into(),
                    after: log.position(),
                    reads: Vec::new(),
                    events: vec![event("a", Some(now))],
                };
                log.append(batch, now, now).unwrap();
            }
            if let Action::Create(..) = log.poll(now) {
                starts.push(now);
                log.created();
            }
        }
        assert_eq!(starts, [3, 253, 503, 753, 1003, 2503]);
        assert_eq!(log.poll(3000), Action::Wait(2753 + IDLE));
        assert_eq!(log.poll(2753 + IDLE), Action::Look(log.next()));
    }

    #[test]
    fn a_write_contains_whole_batches_up_to_8_mib() {
        let (mut log, _) = open(BTreeMap::new(), 0);
        let batch = |id: u128, count: u64| Batch {
            id,
            after: Position::default(),
            reads: Vec::new(),
            events: (0..count)
                .map(|index| Event { size: VALUE, ..event(&format!("{id}/{index}"), Some(0)) })
                .collect(),
        };
        let mut ends = Vec::new();
        for (id, count) in [(1, 3), (2, 4), (3, 2), (4, 8)] {
            ends.push(log.append(batch(id, count), 0, 0).unwrap());
        }
        let large = Rejection::TooLarge("5/8".into());
        assert_eq!(log.append(batch(5, 9), 0, 0), Err(large));
        assert!(!log.has_room());
        for (now, end) in [(3, ends[1]), (253, ends[2]), (503, ends[3])] {
            let Action::Create(_, file) = log.poll(now) else { panic!("no write at {now} ms") };
            assert_eq!(file.last, end);
            log.created();
        }
    }

    #[test]
    fn a_missing_file_is_found() {
        let (mut log, mut files) = open(BTreeMap::new(), 0);
        let mut now = 0;
        for value in 0..5 {
            append(&mut log, event("a", Some(value)), 0);
            now = write(&mut log, &mut files, now);
        }
        for name in files.keys().rev().skip(1) {
            let mut rest = files.clone();
            rest.remove(name);
            assert_eq!(Log::replay(rest).unwrap_err(), *name);
        }
    }
}
