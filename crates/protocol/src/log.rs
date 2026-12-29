//! The log, as a state machine.
//!
//! [`Log`] orders the events of batches, and decides what is written to the storage and when, which
//! events are durable, and what is deleted. Its caller performs each decision and reports the
//! outcome. Time is an argument, in milliseconds since 1970. `now` is the time of the storage when the
//! log was opened, continued by a monotonic clock, so a clock that is set does not change it.
//!
//! # Storage
//!
//! The storage contains [`File`]s, each under a position as its *name*. A file states which events the
//! log has in a range of positions. There are three forms:
//!
//! | File | Name | Range |
//! |---|---|---|
//! | of a write | the first position after the durable ones | from the name on |
//! | of an opening | the first position after the durable ones | the name, without an event |
//! | of a compaction | a position that an earlier write has reserved | from an earlier position on |
//!
//! The files of writes and openings are created only if the name does not exist. A process begins with
//! the file of an opening, which is never deleted. It has the only name that the process before it can
//! still create, so that process does not write anymore, whenever it continues.
//!
//! The files of a compaction contain the events that are kept. Their names are consecutive, and so are
//! their ranges, from the first position to the last one that was reserved for the compaction. It is
//! *complete* when all of them are stored. The log consists of the last complete compaction, and of the
//! files with greater names of writes and openings. Every other file is without effect: the compaction
//! has deleted what it does not contain, and an incomplete one has replaced nothing.
//!
//! A process deletes the files with smaller names after the compaction is complete, and then the blobs
//! that no event references.
//!
//! # Requests of a replaced process
//!
//! A request can arrive after another process has opened the log, or has compacted it:
//!
//! - A file of a write has the name of the opening, and is not created. If it had already been stored
//!   and was deleted by a compaction, it is stored again, without effect. A process never uses the
//!   name for other contents, which would be lost.
//! - A file of a compaction has no effect if a later compaction is complete. Otherwise, it can complete
//!   its own. The log then has the same current events as before, but an event that had expired is
//!   deleted, also if the call of a later one names it.
//! - The deletion of a file follows the compaction that replaces it.
//! - The deletion of a blob is harmless unless the blob is stored again before the deletion arrives. It
//!   has not been stored or referenced for 30 days, and a replaced process ends within a minute. This is
//!   an assumption: a machine that was suspended is not resumed after another process has opened the
//!   log.
//!
//! # Examples
//!
//! ```
//! use std::collections::BTreeMap;
//! use locket_protocol::log::{self, Action, Batch, Event, File, Log};
//!
//! let mut files = BTreeMap::new();
//!
//! // Open the log: read every file, and create the next one.
//! let name = log::next(&files);
//! files.insert(name, File::opening(name));
//! let mut log = Log::open(files.clone(), BTreeMap::new()).expect("no file is missing");
//!
//! // Order an event.
//! let stock = Event {
//!     key: "stock@1/tea".into(),
//!     is_removal: false,
//!     events: Vec::new(),
//!     blobs: Vec::new(),
//!     size: 1,
//!     value: 5,
//! };
//! let batch = Batch { id: 7, after: log.position(), reads: Vec::new(), events: vec![stock] };
//! let position = log.append(batch, 1_000, 1_000).expect("there is no conflict");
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

/// The average time between the starts of two writes under constant load.
const WRITE_INTERVAL: u64 = 250;

/// The time by which writes can be ahead of that average, so 240 writes can follow without a pause.
const WRITE_BURST: u64 = 240 * WRITE_INTERVAL;

/// The time after which the log looks whether it was replaced, and whether something has expired.
const LOOK: u64 = 60 * 1000;

/// The size of the largest event: a value of 1 MiB, its key and its author.
const EVENT: usize = (1 << 20) + (4 << 10);

/// The size of the largest write, and of the largest batch.
const WRITE: usize = 8 << 20;

/// The size of the events that are not durable, above which no batch is appended.
const PENDING: usize = 16 << 20;

/// The size at which a file of a compaction ends.
const PART: usize = 64 << 20;

/// The size by which the files of writes exceed those of the last compaction when they are compacted.
const COMPACTION: usize = 64 << 20;

/// What a file adds to its size, since reading it takes a request.
const REQUEST: usize = 64 << 10;

/// The time that an event and a blob are kept after nothing current refers to them.
const RETENTION: u64 = 30 * DAY;

/// The time for which what has expired can remain. Two compactions that delete it are a day apart.
const DAY: u64 = 24 * 60 * 60 * 1000;

/// The number of events after which a page ends.
const PAGE: usize = 1000;

/// The digest of a blob.
pub type Digest = [u8; 32];

/// An event that a caller appends, with a value that the log does not interpret.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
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
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Ordered<V> {
    /// The place of the event.
    pub position: Position,
    /// The time at which it was ordered.
    pub time: u64,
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
    /// The batch was computed from an earlier state: a key that it publishes or has read has a later
    /// event, or could have had one that was deleted.
    Conflict,
    /// The storage does not have a blob that the batch references.
    MissingBlob(Digest),
    /// The value of the key is larger than 1 MiB, or the batch is larger than 8 MiB.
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
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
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

    /// Returns whether this is the first file of a process.
    fn is_opening(&self) -> bool {
        self.first == self.last && self.events.is_empty()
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
    /// Create a file, and call [`Log::created`], or [`Log::exists`] if the name exists. If there is
    /// no file with this name anymore, another process has opened the log and deleted it: end.
    Create(Position, File<V>),
    /// Read the file with this name, and call [`Log::exists`] if there is one.
    Look(Position),
    /// End, since another process has opened the log.
    Close,
}

/// Returns the name of the file that follows `files`.
#[must_use]
pub fn next<V>(files: &BTreeMap<Position, File<V>>) -> Position {
    let mut last = Position::default();
    for file in files.values() {
        last = last.max(file.last);
    }
    last.next()
}

/// Returns the first and the last name of the last compaction that is complete. Without one, no
/// position is between them.
fn last_compaction<V>(files: &BTreeMap<Position, File<V>>) -> (Position, Position) {
    let mut last = (Position::default().next(), Position::default());
    for (name, file) in files {
        if file.first < *name
            && let Some(end) = compaction_end(files, *name)
        {
            last = (*name, end);
        }
    }
    last
}

/// Returns the last name of the compaction whose first file has the name `name`, if it is complete.
fn compaction_end<V>(files: &BTreeMap<Position, File<V>>, mut name: Position) -> Option<Position> {
    let mut first = Position::default().next();
    while let Some(file) = files.get(&name) {
        if file.first != first {
            return None;
        }
        // Only the last range contains the names, which were reserved for the compaction.
        if file.last >= name {
            return Some(name);
        }
        first = file.last.next();
        name = name.next();
    }
    None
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
    /// The last position of the last compaction. Events up to it can have been deleted.
    compacted_to: Position,
    /// The size of the events that are not durable.
    pending: usize,
    /// The value of `now` before which the first event that is not durable waits for others.
    ready_at: u64,
    /// The value of `now` at which the next write starts at the average rate. This is the generic cell
    /// rate algorithm: a write can start earlier by `WRITE_BURST`.
    write_at: u64,
    /// The value of `now` at which the log looks whether it was replaced.
    look_at: u64,
    /// The last position and the size of the write that has started.
    write: Option<(Position, usize)>,
    /// The names of the files that the next compaction replaces.
    files: BTreeSet<Position>,
    /// The size of the files of writes since the last compaction, each with `REQUEST` more.
    written: usize,
    /// The size of the files of the last compaction.
    compacted: usize,
    /// The names of the compaction that is due or runs, the first and the last one, and the value of
    /// `now` at which they were reserved.
    compaction: Option<(Position, Position, u64)>,
    is_replaced: bool,
}

/// Opening the log.
impl<V> Log<V> {
    /// Returns the log that `files` contain by their names, the last of which is the file of this
    /// opening. `blobs` are those in the storage, with the times at which they were stored.
    ///
    /// Before that, the caller lists and reads the files, creates the file [`opening`](File::opening)
    /// with the name [`next`], and lists the files again. The process that had opened the log before
    /// can write and compact it until then. So the caller begins again if a file does not exist anymore
    /// when it is read, if the name exists, or if the second list differs from the first by more than
    /// the opening. It does not have to read a file again: if the name was deleted and created again,
    /// a complete compaction has replaced the file.
    ///
    /// # Errors
    ///
    /// Returns a position that no file contains, so one is lost.
    pub fn open(
        files: BTreeMap<Position, File<V>>,
        blobs: BTreeMap<Digest, u64>,
    ) -> Result<Self, Position> {
        let (start, end) = last_compaction(&files);
        let mut log = Self {
            events: Vec::new(),
            current: BTreeMap::new(),
            blobs,
            position: Position::default(),
            durable: Position::default(),
            compacted_to: Position::default(),
            pending: 0,
            ready_at: 0,
            write_at: 0,
            look_at: 0,
            write: None,
            files: BTreeSet::new(),
            written: 0,
            compacted: 0,
            compaction: None,
            is_replaced: false,
        };
        for (name, file) in files {
            let is_compacted = start <= name && name <= end;
            if is_compacted {
                log.compacted += file.size();
                log.compacted_to = file.last;
            }
            if !file.is_opening() {
                log.files.insert(name);
                if !is_compacted {
                    log.written += file.size() + REQUEST;
                }
            }
            if is_compacted || name > end && file.first == name {
                if file.first > log.position.next() {
                    return Err(log.position.next());
                }
                log.position = file.last;
                for event in file.events {
                    log.push(event);
                }
            }
        }
        log.durable = log.position;
        Ok(log)
    }

    /// Adds an event, which supersedes that of its key.
    fn push(&mut self, event: Ordered<V>) {
        if event.event.is_removal {
            self.current.remove(&event.event.key);
        } else {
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
            self.add_current(prefix, &mut positions);
        }
        let mut events = Vec::new();
        for position in positions {
            events.push(self.events[self.following_index(position) - 1].clone());
        }
        Page { events, position: self.position }
    }

    /// Adds the positions of the current events whose keys start with `prefix`.
    fn add_current(&self, prefix: &Key, positions: &mut BTreeSet<Position>) {
        for (key, position) in self.current.range(prefix.clone()..) {
            if !key.starts_with(prefix) {
                return;
            }
            positions.insert(*position);
        }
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
    /// position up to which what it has read is unchanged. A batch that was computed before the last
    /// compaction conflicts, since the log can have deleted the events that decide this.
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
        if batch.after < self.compacted_to || self.conflicts(&batch) {
            return Err(Rejection::Conflict);
        }
        let size = self.size(&batch)?;
        if self.position == self.durable {
            self.ready_at = now + WRITE_DELAY;
        }
        self.pending += size;
        // A clock that is behind does not make an event older than it is.
        let time = time.max(now);
        for event in batch.events {
            self.position = self.position.next();
            let position = self.position;
            self.push(Ordered { position, time, batch: batch.id, event });
        }
        Ok(self.position)
    }

    /// Returns whether a later event has a key that `batch` publishes or has read.
    fn conflicts(&self, batch: &Batch<V>) -> bool {
        for event in &self.events[self.following_index(batch.after)..] {
            let key = &event.event.key;
            if starts_with_any(key, &batch.reads) || publishes(batch, key) {
                return true;
            }
        }
        false
    }

    /// Returns the size of `batch`, or the reason why it can't be appended.
    fn size(&self, batch: &Batch<V>) -> Result<usize, Rejection> {
        let mut size = 0;
        for event in &batch.events {
            size += event.size;
            if event.size > EVENT || size > WRITE {
                return Err(Rejection::TooLarge(event.key.clone()));
            }
            if let Some(blob) = self.missing_blob(&event.blobs) {
                return Err(Rejection::MissingBlob(blob));
            }
        }
        Ok(size)
    }

    // r[log.blobs]
    fn missing_blob(&self, blobs: &[Digest]) -> Option<Digest> {
        for blob in blobs {
            if !self.blobs.contains_key(blob) {
                return Some(*blob);
            }
        }
        None
    }

    /// Adds a blob that is in the storage.
    pub fn stored(&mut self, blob: Digest, now: u64) {
        self.blobs.insert(blob, now);
    }
}

/// Writing.
impl<V: Clone> Log<V> {
    /// Returns what the caller does next, after it has reported the outcome of the previous action.
    ///
    /// A write contains whole batches. If a compaction is due, a write that contains every event, or no
    /// event if there is none, reserves the names of its files.
    pub fn poll(&mut self, now: u64) -> Action<V> {
        if self.is_replaced {
            return Action::Close;
        }
        let start = self.ready_at.max(self.write_at.saturating_sub(WRITE_BURST));
        if now < start {
            return Action::Wait(start);
        }
        let looks = now >= self.look_at;
        if looks {
            self.look_at = now + LOOK;
        }
        let is_large = self.written >= self.compacted + COMPACTION;
        let is_due = self.compaction.is_none() && (is_large || looks && self.has_expired(now));
        let name = self.durable.next();
        if self.position == self.durable && !is_due {
            return if looks { Action::Look(name) } else { Action::Wait(self.look_at) };
        }
        if self.position == self.durable {
            self.position = name;
        }
        self.write_at = self.write_at.max(now) + WRITE_INTERVAL;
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
        if is_due && end == self.events.len() {
            // An estimate, since `written` does not contain what was stored between the reservation and
            // the start of the last compaction. `compact` uses no other names than these.
            let count = (self.written + self.compacted + size) / PART + 1;
            let start = self.position.next();
            for _ in 0..count {
                self.position = self.position.next();
            }
            self.compaction = Some((start, self.position, now));
        }
        let last =
            if end < self.events.len() { self.events[end - 1].position } else { self.position };
        self.write = Some((last, size));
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
        if let Some((last, size)) = self.write.take() {
            self.files.insert(self.durable.next());
            self.durable = last;
            self.pending -= size;
            self.written += size + REQUEST;
        }
    }

    /// Decides whose file has the name that this process creates next.
    ///
    /// Only this process and an opening can create it. The answer to an earlier request can be lost,
    /// so the file is that of this process unless it is an opening.
    pub fn exists(&mut self, file: &File<V>) {
        if self.write.is_some() && !file.is_opening() {
            self.created();
        } else {
            self.is_replaced = true;
        }
    }
}

/// Compaction and retention.
impl<V: Clone> Log<V> {
    /// Returns whether something has expired more than a day before `now`.
    fn has_expired(&self, now: u64) -> bool {
        let time = now.saturating_sub(DAY);
        !self.expired(time, self.durable).is_empty() || !self.unused_blobs(time).is_empty()
    }

    // r[log.retention]
    /// Returns the events that are not kept at `time`, as if the log ended at `last`.
    ///
    /// An event is kept while it is current or is named by the call of a current event, and for 30 days
    /// after that. A removal is also kept while an older event of its key is, which would be current
    /// without it.
    fn expired(&self, time: u64, last: Position) -> BTreeSet<Position> {
        let start = time.saturating_sub(RETENTION);
        let count = self.following_index(last);
        // The events that are kept for themselves, and those that their calls name.
        let mut needed = BTreeSet::new();
        // The time of the next event of each key.
        let mut next = BTreeMap::new();
        let mut index = count;
        while index > 0 {
            index -= 1;
            let Ordered { position, time, event, .. } = &self.events[index];
            let end = next.insert(event.key.clone(), *time).unwrap_or(u64::MAX);
            // A removal is never current.
            if end > start && (!event.is_removal || *time > start) {
                needed.insert(*position);
                for position in &event.events {
                    needed.insert(*position);
                }
            }
        }
        let (mut expired, mut keys) = (BTreeSet::new(), BTreeSet::new());
        for Ordered { position, event, .. } in &self.events[..count] {
            if needed.contains(position) || event.is_removal && keys.contains(&event.key) {
                keys.insert(&event.key);
            } else {
                expired.insert(*position);
            }
        }
        expired
    }

    // r[log.retention]
    /// Returns the blobs that were stored 30 days before `time`, and that no event references.
    fn unused_blobs(&self, time: u64) -> BTreeSet<Digest> {
        let mut blobs = BTreeSet::new();
        for (blob, stored) in &self.blobs {
            if *stored <= time.saturating_sub(RETENTION) {
                blobs.insert(*blob);
            }
        }
        for event in &self.events {
            for blob in &event.event.blobs {
                blobs.remove(blob);
            }
        }
        blobs
    }

    /// Forgets the events that had expired when the names of the compaction were reserved, and returns
    /// its files by their names, or `None` if no compaction is due.
    ///
    /// The caller stores one after another, and then calls [`compacted`](Self::compacted). No other
    /// process creates a file with these names, so it can write them in any way.
    pub fn compact(&mut self) -> Option<Vec<(Position, File<V>)>> {
        let (mut name, end, time) = self.compaction?;
        // The names are reserved by a durable write.
        if !self.is_durable(end) {
            return None;
        }
        self.compacted_to = end;
        let expired = self.expired(time, end);
        for event in mem::take(&mut self.events) {
            if !expired.contains(&event.position) {
                self.events.push(event);
            }
        }
        let mut files = Vec::new();
        let (mut last, mut size, mut events) = (Position::default(), 0, Vec::new());
        let mut first = last.next();
        for event in &self.events {
            if event.position <= end {
                // The last file contains the rest.
                if size >= PART && name < end {
                    files.push((name, File { first, last, events }));
                    (name, first, size, events) = (name.next(), last.next(), 0, Vec::new());
                }
                size += event.event.size;
                last = event.position;
                events.push(event.clone());
            }
        }
        files.push((name, File { first, last: end, events }));
        (self.written, self.compacted) = (0, 0);
        for (name, file) in &files {
            self.files.insert(*name);
            self.compacted += file.size();
        }
        Some(files)
    }

    /// Ends the compaction after its files are stored, and returns the files and the blobs that can be
    /// deleted.
    ///
    /// The caller stores no blob until these are deleted, since one of them can be stored again.
    pub fn compacted(&mut self, now: u64) -> (BTreeSet<Position>, BTreeSet<Digest>) {
        let mut files = BTreeSet::new();
        if let Some((start, _, _)) = self.compaction.take() {
            for name in mem::take(&mut self.files) {
                if name < start {
                    files.insert(name);
                } else {
                    self.files.insert(name);
                }
            }
        }
        let blobs = self.unused_blobs(now);
        for blob in &blobs {
            self.blobs.remove(blob);
        }
        (files, blobs)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns a log that has been opened, and what the storage contains.
    fn open(mut files: Files) -> (Log<u64>, Files) {
        let name = next(&files);
        files.insert(name, File::opening(name));
        (reopen(&files), files)
    }

    fn reopen(files: &Files) -> Log<u64> {
        Log::open(files.clone(), BTreeMap::new()).unwrap()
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

    /// Writes the file with which a compaction begins, and runs it.
    fn compact(log: &mut Log<u64>, files: &mut Files, now: u64) {
        let Action::Create(name, file) = log.poll(now) else { panic!("no compaction is due") };
        assert!(files.insert(name, file).is_none());
        log.created();
        finish(log, files, now);
    }

    /// Runs a compaction that has begun.
    fn finish(log: &mut Log<u64>, files: &mut Files, now: u64) {
        for (name, file) in log.compact().unwrap() {
            assert!(files.insert(name, file).is_none());
        }
        for name in log.compacted(now).0 {
            files.remove(&name);
        }
    }

    fn values(page: &Page<u64>) -> Vec<(String, u64)> {
        page.events.iter().map(|it| (it.event.key.to_string(), it.event.value)).collect()
    }

    // r[log.retention]
    #[test]
    fn an_event_is_kept_after_it_was_current() {
        let (mut log, mut files) = open(BTreeMap::new());
        // The day, the key, and the value or a removal.
        let history = [
            (1, "a", Some(1)),
            (2, "b", Some(2)),
            (3, "c", Some(3)),
            (4, "d", Some(4)),
            (5, "a", Some(5)),
            (6, "c", None),
            (50, "b", Some(7)),
            (52, "d", None),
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
        assert_eq!(log.blobs.keys().map(|blob| blob[0]).collect::<Vec<_>>(), [2, 4, 5, 7, 8]);
        // What has expired on the day 80 is deleted on the day 81, and on the day 82 on the day 83.
        assert_eq!(log.poll(81 * DAY - 1), Action::Look(log.durable.next()));
        compact(&mut log, &mut files, 81 * DAY + LOOK);
        assert_eq!(indices(&log), [4, 5, 7, 8]);
        compact(&mut log, &mut files, 83 * DAY);
        assert_eq!(indices(&log), [5, 7]);
        assert_eq!(indices(&reopen(&files)), [5, 7]);
    }

    // r[log.retention]
    #[test]
    fn what_a_call_names_is_kept_and_does_not_become_current() {
        let (mut log, mut files) = open(BTreeMap::new());
        append(&mut log, event("old", None), DAY);
        let order = append(&mut log, event("order", Some(1)), DAY);
        let stock = Event { events: vec![order], ..event("stock", Some(2)) };
        let stock = append(&mut log, stock, DAY);
        append(&mut log, Event { events: vec![stock], ..event("sale", Some(3)) }, DAY);
        append(&mut log, event("order", None), 2 * DAY);
        write(&mut log, &mut files, 0);

        compact(&mut log, &mut files, 60 * DAY);
        let start = Position::default();
        let kept = [("order", 1), ("stock", 2), ("sale", 3), ("order", 0)];
        let kept = kept.map(|(key, value)| (key.to_owned(), value));
        assert_eq!(values(&log.following(&[Key::ALL], start)), kept);
        let (mut log, mut files) = open(files);
        assert_eq!(values(&log.following(&[Key::ALL], start)), kept);
        assert_eq!(values(&log.current(&[Key::ALL])), kept[1..3]);

        append(&mut log, event("stock", Some(4)), 61 * DAY);
        write(&mut log, &mut files, 0);
        // The event `order` is named by an event that is current until the day 61.
        assert_eq!(log.poll(92 * DAY - 1), Action::Look(log.durable.next()));
        compact(&mut log, &mut files, 93 * DAY);
        let kept = [("stock".into(), 2), ("sale".into(), 3), ("stock".into(), 4)];
        assert_eq!(values(&log.following(&[Key::ALL], start)), kept);
    }

    // r[log.durable]
    #[test]
    fn an_event_that_is_lost_supersedes_nothing() {
        let (mut log, mut files) = open(BTreeMap::new());
        append(&mut log, event("old", None), DAY);
        append(&mut log, event("a", Some(1)), DAY);
        write(&mut log, &mut files, 0);
        let Action::Create(name, file) = log.poll(60 * DAY) else { panic!("no compaction is due") };
        files.insert(name, file);
        log.created();
        append(&mut log, event("a", Some(2)), 60 * DAY);
        // Even if the process continues after 30 days.
        finish(&mut log, &mut files, 100 * DAY);
        assert_eq!(values(&reopen(&files).current(&[Key::ALL])), [("a".into(), 1)]);
    }

    #[test]
    fn a_write_starts_after_3_ms_and_on_average_every_250_ms() {
        let (mut log, _) = open(BTreeMap::new());
        let mut starts = Vec::new();
        // One event every 10 ms for 100 s, a pause of 10 s, and one event every 10 ms again.
        for now in 0..120_000 {
            if now % 10 == 0 && !(100_000..110_000).contains(&now) {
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
        let count = |from, to| starts.iter().filter(|start| (from..to).contains(*start)).count();
        assert_eq!(starts[..3], [3, 13, 23]);
        // 240 writes, and those of the average rate meanwhile.
        assert_eq!(count(0, 100_000), 240 + 400);
        assert_eq!(count(50_000, 100_000), 200);
        // The pause permits 40 writes more.
        assert_eq!(count(110_000, 110_400), 40);
        assert_eq!(count(115_000, 120_000), 20);
        assert!(matches!(log.poll(200_000), Action::Create(..)));
        log.created();
        assert_eq!(log.poll(200_000), Action::Wait(200_000 + LOOK));
        assert_eq!(log.poll(200_000 + LOOK), Action::Look(log.durable.next()));
    }

    #[test]
    fn a_write_contains_whole_batches_up_to_8_mib() {
        let (mut log, _) = open(BTreeMap::new());
        let batch = |id: u128, count: u64| Batch {
            id,
            after: Position::default(),
            reads: Vec::new(),
            events: (0..count)
                .map(|index| Event { size: 1 << 20, ..event(&format!("{id}/{index}"), Some(0)) })
                .collect(),
        };
        let mut ends = Vec::new();
        for (id, count) in [(1, 3), (2, 4), (3, 2), (4, 8)] {
            ends.push(log.append(batch(id, count), 0, 0).unwrap());
        }
        let large = Rejection::TooLarge("5/8".into());
        assert_eq!(log.append(batch(5, 9), 0, 0), Err(large));
        assert!(!log.has_room());
        for end in &ends[1..] {
            let Action::Create(_, file) = log.poll(3) else { panic!("no write before {end}") };
            assert_eq!(file.last, *end);
            log.created();
        }
    }

    #[test]
    fn a_compaction_that_has_ended_early_changes_nothing() {
        let (mut log, mut files) = open(BTreeMap::new());
        let (mut now, mut value) = (100 * DAY, 0);
        // The third compaction is the first with several files.
        for index in 0..3 {
            while log.compaction.is_none() {
                let key = format!("a/{}", value % 250);
                append(&mut log, Event { size: 1 << 20, ..event(&key, Some(value)) }, now);
                now = write(&mut log, &mut files, now);
                value += 1;
            }
            if index < 2 {
                finish(&mut log, &mut files, now);
            }
        }
        let (expected, position, mut opened) = (log.events.clone(), log.position, files);
        let compacted = log.compact().unwrap();
        let count = compacted.len();
        for (name, file) in compacted {
            opened.insert(name, file);
            // Another process opens the log, and can compact it.
            let log = reopen(&opened);
            assert_eq!(log.events, expected);
            assert_eq!(log.position, position);
        }
        assert!(count > 3, "{count} files");
        for name in log.compacted(now).0 {
            opened.remove(&name);
            assert_eq!(reopen(&opened).events, expected);
        }
        // The files of the openings and of the compaction.
        assert_eq!(opened.len(), 1 + count);
    }

    // r[log.durable]
    #[test]
    fn the_files_of_two_compactions_are_not_combined() {
        let (mut first, mut files) = open(BTreeMap::new());
        let order = append(&mut first, event("order", Some(1)), DAY);
        // The files of a compaction are two.
        for number in 0..70 {
            let event = Event { size: 1 << 20, ..event(&format!("file/{number}"), Some(1)) };
            append(&mut first, event, DAY);
        }
        append(&mut first, event("order", None), 2 * DAY);
        write(&mut first, &mut files, 0);
        let Action::Create(name, file) = first.poll(60 * DAY) else { panic!("none is due") };
        files.insert(name, file);
        first.created();
        // They arrive after another process has opened the log and has begun a compaction, which
        // keeps the event and its removal.
        let late = first.compact().unwrap();
        let (mut second, mut files) = open(files);
        append(&mut second, Event { events: vec![order], ..event("sale", Some(1)) }, 60 * DAY);
        let mut now = write(&mut second, &mut files, 60 * DAY);
        let expected = second.current(&[Key::ALL]).events;
        while second.compaction.is_none() {
            now += LOOK;
            if let Action::Create(name, file) = second.poll(now) {
                files.insert(name, file);
                second.created();
            }
        }
        let compacted = second.compact().unwrap();
        assert_eq!((late.len(), compacted.len()), (2, 2));
        let current = |files: &Files| reopen(files).current(&[Key::ALL]).events;
        for (name, file) in [&compacted[..1], &late, &compacted[1..]].concat() {
            assert!(files.insert(name, file).is_none());
            assert_eq!(current(&files), expected);
        }
        for name in second.compacted(now).0 {
            files.remove(&name);
            assert_eq!(current(&files), expected);
        }
    }

    // r[log.conflict]
    #[test]
    fn a_batch_from_before_a_compaction_conflicts() {
        let (mut log, mut files) = open(BTreeMap::new());
        append(&mut log, event("stock", Some(1)), DAY);
        let batch = Batch {
            id: 99,
            after: log.position(),
            reads: vec!["stock".into()],
            events: vec![event("order", Some(1))],
        };
        let sold = append(&mut log, event("stock", None), 2 * DAY);
        write(&mut log, &mut files, 0);
        compact(&mut log, &mut files, 60 * DAY);
        // The removal has been deleted.
        assert_eq!(log.following(&[Key::ALL], batch.after).events, []);
        let (conflict, now) = (Err(Rejection::Conflict), 60 * DAY);
        assert_eq!(log.append(batch.clone(), now, now), conflict);
        assert_eq!(reopen(&files).append(batch.clone(), now, now), conflict);
        // Also a batch that the log had contained.
        let repeated = Batch { id: 1, after: 1.into(), ..batch.clone() };
        assert_eq!(log.append(repeated, now, now), conflict);
        assert!(log.append(Batch { after: log.position(), ..batch }, now, now).unwrap() > sold);
    }

    // r[log.durable]
    #[test]
    fn a_compaction_uses_only_the_reserved_names() {
        let (mut log, mut files) = open(BTreeMap::new());
        let fill = |log: &mut Log<u64>, files: &mut Files, count| {
            for _ in 0..count {
                let key = log.position().next().to_string();
                append(log, Event { size: 1 << 20, ..event(&key, Some(0)) }, 0);
                write(log, files, 0);
            }
        };
        fill(&mut log, &mut files, 64);
        // These are written after the names were reserved, and before the compaction runs.
        fill(&mut log, &mut files, 192);
        finish(&mut log, &mut files, 0);
        fill(&mut log, &mut files, 128);
        finish(&mut log, &mut files, 0);
        assert_eq!(reopen(&files).events, log.events);
    }

    // r[log.retention]
    #[test]
    fn a_blob_is_kept_while_the_files_contain_its_event() {
        let (mut log, mut files) = open(BTreeMap::new());
        log.stored([1; 32], 0);
        append(&mut log, event("old", None), DAY);
        append(&mut log, Event { blobs: vec![[1; 32]], ..event("a", Some(1)) }, DAY);
        append(&mut log, event("a", Some(2)), 30 * DAY);
        write(&mut log, &mut files, 0);
        let Action::Create(name, file) = log.poll(60 * DAY - 1) else { panic!("none is due") };
        files.insert(name, file);
        log.created();
        files.extend(log.compact().unwrap());
        // The event expires while the files are stored.
        assert_eq!(log.compacted(60 * DAY).1, BTreeSet::new());
        let kept = [("a".to_owned(), 1), ("a".to_owned(), 2)];
        assert_eq!(values(&reopen(&files).following(&[Key::ALL], 0.into())), kept);
    }

    #[test]
    fn a_missing_file_is_found() {
        let (mut log, mut files) = open(BTreeMap::new());
        let mut now = 0;
        for value in 0..5 {
            append(&mut log, event("a", Some(value)), 0);
            now = write(&mut log, &mut files, now);
        }
        for name in files.keys().rev().skip(1) {
            let mut rest = files.clone();
            rest.remove(name);
            assert_eq!(Log::open(rest, BTreeMap::new()).unwrap_err(), *name);
        }
    }
}
