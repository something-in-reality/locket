//! The events: one file, which holds each batch as it was appended, and an index of it in memory.
//!
//! The file `events` is a sequence of frames. The first is its [`Head`], and each one after is a
//! [`Batch`]: the postcard of the value and the first bytes of its BLAKE3 hash, encoded so that no
//! byte of them is 0 (COBS), then a 0. So a frame is read from any 0 on, and one cut short or
//! damaged is told from a whole one.
//!
//! An append writes one frame at the file's end and returns once the disk holds it, so a power cut
//! tears at most the last frame, which no append had acknowledged. A deleted event is deleted from
//! the index alone. Once more of the file is of deleted events than of kept ones, or its end is not
//! a frame that the disk holds, it is written again: to `events.new`, which then takes the name
//! `events`. So `events` only ever grows or is replaced whole, and a copy of it taken at any time,
//! by reading it from start to end, is a file that opens with every event appended before the copy
//! began.
//!
//! The room for a frame is reserved before it is written, so a full disk refuses an append and
//! leaves the file as it is: the next one needs room for its own frame alone.
//!
//! A process that ends after a sync fails leaves a last frame that is read, though the disk may not
//! hold it ([`disk`]). So a file is opened by writing its last frame again, with the same bytes, and
//! syncing it. Where a full disk refuses that, the file is read, and is written again before the
//! next append.
//!
//! A copy may be opened after the database that it is of went on without it, whose readers then have
//! positions that the copy never gave. So each time a file is opened, its positions go on from the
//! time in milliseconds, which is past every position given before, and a read from a position that
//! was given elsewhere is refused.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead as _, BufReader, BufWriter, Write as _};
use std::ops::Bound;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kernel::blocking;
use parking_lot::{Mutex, RwLock};
use schema::database::{Conflict, Expected, File, Hash, Page, Position, Put, Record, Start};
use schema::{Caller, Retention, TopicName};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::disk;
use crate::error::{Error, Unreadable};
use crate::files::Files;

/// The format of the file this version writes and reads.
const FORMAT: u32 = 1;

/// The number of bytes of a frame's hash that it holds.
const CHECK: usize = 8;

/// The most events a page holds.
const PAGE: usize = 256;

/// The bytes of values at which a page ends.
const PAGE_BYTES: u64 = 1 << 20;

/// The bytes of deleted events that the file holds at most before it is written again.
const SPARE: u64 = 1 << 20;

/// What an append answers: the position of its first event, or the conflict of the first put whose
/// condition does not hold.
pub(crate) type Appended = Result<Position, Conflict>;

/// The first frame of the file: its format, and the position and time of the last event of the
/// database when the file was written, which the file may not hold.
///
/// Its numbers are of a fixed size, so that a file written again is no longer up to any event than
/// the file it replaces. A copy that takes as many bytes as the file had when it began then holds
/// every event of then, whichever of the two it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Head {
    format: u32,
    #[serde(with = "postcard::fixint::le")]
    last: u64,
    #[serde(with = "postcard::fixint::le")]
    time: u64,
}

impl Head {
    /// Returns the head of a file whose events end at `last`, at `time`.
    fn new(last: Position, time: u64) -> Head {
        Head {
            format: FORMAT,
            last: last.into(),
            time,
        }
    }
}

/// The events of one append, or those of them still kept when the file was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Batch {
    topic: TopicName,
    by: Caller,
    /// In milliseconds since the Unix epoch.
    time: u64,
    cause: Option<Position>,
    events: Vec<Event>,
}

/// One event of a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Event {
    position: Position,
    key: Option<String>,
    value: Option<Vec<u8>>,
    file: Option<File>,
}

/// The events of the database, in its directory.
pub(crate) struct Store {
    directory: PathBuf,
    state: RwLock<State>,
    /// Whether a write failed midway, after which the file may end with part of a frame, or not be
    /// the one named `events`. Locked while a write is made.
    failed: Mutex<bool>,
    /// The position of the last event, published after each write.
    stored: watch::Sender<Position>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("last", &*self.stored.borrow())
            .finish_non_exhaustive()
    }
}

/// The file, and the index of the events kept.
struct State {
    file: Arc<fs::File>,
    /// The end of the last whole frame, where the next one is written.
    end: u64,
    last: Position,
    time: u64,
    /// The last position in the file when it was opened, and the one its positions went on from: none
    /// between them is of this database.
    opened: (Position, Position),
    /// The frames that hold a kept event, by where they begin.
    frames: BTreeMap<u64, Frame>,
    topics: BTreeMap<TopicName, Topic>,
    /// The number of kept events that name each file.
    files: BTreeMap<Hash, usize>,
}

/// A frame of the file: its bytes, and the number of its events that are kept.
#[derive(Debug, Clone, Copy)]
struct Frame {
    bytes: u64,
    kept: usize,
}

/// The kept events of a topic, and the newest of each key.
#[derive(Default)]
struct Topic {
    events: BTreeMap<Position, Kept>,
    newest: BTreeMap<Option<Arc<str>>, Position>,
}

/// What the index says of an event: enough to choose it, and the frame that holds it.
struct Kept {
    key: Option<Arc<str>>,
    /// The bytes of its value, or `None` for a removal.
    value: Option<u64>,
    file: Option<File>,
    time: u64,
    frame: u64,
}

impl Topic {
    /// Returns the position of the newest event of `key`, if that event has a value.
    fn valued(&self, key: Option<&str>) -> Option<Position> {
        let newest = self.newest.get(&key.map(Arc::from))?;
        self.events[newest].value.is_some().then_some(*newest)
    }

    /// Returns whether the event `kept`, at `position`, is the newest of its key.
    fn is_newest(&self, position: Position, kept: &Kept) -> bool {
        self.newest.get(&kept.key) == Some(&position)
    }
}

impl State {
    /// Returns the state of `file`, whose head `head` ends at `end`.
    fn new(file: fs::File, head: Head, end: u64) -> State {
        State {
            file: Arc::new(file),
            end,
            last: head.last.into(),
            time: head.time,
            opened: (head.last.into(), head.last.into()),
            frames: BTreeMap::new(),
            topics: BTreeMap::new(),
            files: BTreeMap::new(),
        }
    }

    /// Adds the events of `batch`, whose frame of `bytes` bytes begins at the end.
    fn add(&mut self, batch: &Batch, bytes: u64) {
        let topic = self.topics.entry(batch.topic.clone()).or_default();
        for event in &batch.events {
            let key: Option<Arc<str>> = event.key.as_deref().map(Arc::from);
            topic.newest.insert(key.clone(), event.position);
            if let Some(file) = event.file {
                *self.files.entry(file.hash).or_default() += 1;
            }
            let kept = Kept {
                key,
                value: event.value.as_ref().map(|value| size(value)),
                file: event.file,
                time: batch.time,
                frame: self.end,
            };
            topic.events.insert(event.position, kept);
            self.last = self.last.max(event.position);
        }
        let kept = batch.events.len();
        self.frames.insert(self.end, Frame { bytes, kept });
        self.time = self.time.max(batch.time);
        self.end += bytes;
    }

    /// Deletes the event of `topic` at `position` from the index.
    fn delete(&mut self, topic: &TopicName, position: Position) {
        let held = (self.topics.get_mut(topic)).expect("the topic of a kept event");
        let kept = held.events.remove(&position).expect("a kept event");
        if held.is_newest(position, &kept) {
            held.newest.remove(&kept.key);
        }
        if let Some(file) = kept.file {
            let named = self.files.get_mut(&file.hash).expect("a named file");
            *named -= 1;
            if *named == 0 {
                self.files.remove(&file.hash);
            }
        }
        let frame = self.frames.get_mut(&kept.frame).expect("an event's frame");
        frame.kept -= 1;
        if frame.kept == 0 {
            self.frames.remove(&kept.frame);
        }
    }

    /// Returns whether the event of `topic` at `position` is kept.
    fn keeps(&self, topic: &TopicName, position: Position) -> bool {
        let topic = self.topics.get(topic);
        topic.is_some_and(|topic| topic.events.contains_key(&position))
    }

    /// Returns whether the file holds more of deleted events than of kept ones.
    fn is_spent(&self) -> bool {
        let kept: u64 = self.frames.values().map(|frame| frame.bytes).sum();
        self.end - kept > kept.max(SPARE)
    }
}

impl Store {
    /// Opens the store in `directory` at `time`, and makes an empty one if there is none. What it
    /// holds then is on the disk, and not only what an instance that ended had written.
    ///
    /// # Errors
    ///
    /// Returns [`Unreadable`] if the file is in another format or damaged before its last frame, or
    /// is absent while the directory holds the files of events, and the disk's error.
    pub(crate) fn open(directory: &Path, time: u64) -> Result<Store, Error> {
        let path = directory.join("events");
        let mut state = match fs::OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => read(file)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if Files::exist(directory) {
                    return Err(Unreadable::Missing.into());
                }
                let head = Head::new(Position::ZERO, 0);
                let state = write(directory, head, std::iter::empty())?;
                name(directory)?;
                state
            }
            Err(error) => return Err(error.into()),
        };
        let mut failed = state.file.metadata()?.len() != state.end;
        if let Some((at, last)) = state.frames.last_key_value() {
            let (frame, _) = encoded(&state.file, *at, last.bytes)?;
            failed |= disk::write(&state.file, *at, &frame).is_err();
        }
        disk::sync(&state.file)?;
        let begun = state.last.max(Position::from(time));
        state.opened = (state.last, begun);
        state.last = begun;
        Ok(Store {
            directory: directory.to_owned(),
            stored: watch::Sender::new(state.last),
            state: RwLock::new(state),
            failed: Mutex::new(failed),
        })
    }

    /// Returns a receiver of the position of the last event, or the one that positions go on from.
    pub(crate) fn stored(&self) -> watch::Receiver<Position> {
        self.stored.subscribe()
    }

    /// Appends `puts` to `topic` by `by` at `time`, which `cause` caused, at the positions after
    /// the last, if every put's condition holds.
    ///
    /// # Errors
    ///
    /// Returns the disk's error, after which the events may be there once the database is opened
    /// again.
    pub(crate) fn append(
        &self,
        by: Caller,
        time: u64,
        topic: &TopicName,
        puts: Vec<Put>,
        cause: Option<Position>,
    ) -> Result<Appended, Error> {
        let mut failed = self.failed.lock();
        let (first, time) = {
            let state = self.state.read();
            let held = state.topics.get(topic);
            for (index, put) in puts.iter().enumerate() {
                let newest = held.and_then(|held| held.valued(put.key.as_deref()));
                let holds = |expected| Expected::of(newest) == expected;
                if !put.expected.is_none_or(holds) {
                    let index = u32::try_from(index).expect("a batch has at most 256 puts");
                    return Ok(Err(Conflict { index, newest }));
                }
            }
            (state.last.next(), time.max(state.time))
        };
        let mut position = first;
        let mut events = Vec::with_capacity(puts.len());
        for put in puts {
            events.push(Event {
                position,
                key: put.key,
                value: put.value,
                file: put.file,
            });
            position = position.next();
        }
        let batch = Batch {
            topic: topic.clone(),
            by,
            time,
            cause,
            events,
        };
        self.write(&mut failed, &batch)?;
        Ok(Ok(first))
    }

    /// Writes `batch` at the end of the file, and adds its events once the disk holds them. Writes the
    /// file again first if a write `failed`: nothing follows a frame that is not whole.
    fn write(&self, failed: &mut bool, batch: &Batch) -> Result<(), Error> {
        if *failed {
            self.rewrite(failed)?;
        }
        let frame = frame(batch);
        let (file, at) = {
            let state = self.state.read();
            (Arc::clone(&state.file), state.end)
        };
        disk::reserve(&file, at, size(&frame))?;
        *failed = true;
        disk::write(&file, at, &frame)?;
        disk::sync(&file)?;
        *failed = false;
        let mut state = self.state.write();
        state.add(batch, size(&frame));
        self.stored.send_replace(state.last);
        Ok(())
    }

    /// Writes the file again with the kept events alone.
    fn rewrite(&self, failed: &mut bool) -> Result<(), Error> {
        let mut written = {
            let state = self.state.read();
            let batches = state.frames.iter().map(|(at, frame)| {
                let mut batch = batch(&state.file, *at, frame.bytes)?;
                let Batch { topic, events, .. } = &mut batch;
                events.retain(|event| state.keeps(topic, event.position));
                Ok(batch)
            });
            let head = Head::new(state.last, state.time);
            write(&self.directory, head, batches)?
        };
        *failed = true;
        name(&self.directory)?;
        let mut state = self.state.write();
        written.opened = state.opened;
        *state = written;
        *failed = false;
        Ok(())
    }

    /// Deletes each event that the retention of its topic no longer keeps at `time`: in a topic
    /// kept for a period, one appended before it; in a compacted one, each but the newest of its
    /// key. A key whose newest value is deleted is removed, by `by`, so that a reader sees that
    /// event too.
    ///
    /// # Errors
    ///
    /// Returns the disk's error, before which events may have been deleted.
    pub(crate) fn retain(
        &self,
        by: &Caller,
        time: u64,
        retention: impl Fn(&TopicName) -> Retention,
    ) -> Result<(), Error> {
        let mut failed = self.failed.lock();
        let (time, expired) = {
            let state = self.state.read();
            let time = time.max(state.time);
            let expired = |(name, topic): (&TopicName, &Topic)| {
                (name.clone(), expired(topic, retention(name), time))
            };
            (time, state.topics.iter().map(expired).collect::<Vec<_>>())
        };
        for (topic, Expired { events, removed }) in expired {
            if !removed.is_empty() {
                let mut position = self.stored.borrow().next();
                let removals = removed.into_iter().map(|key| {
                    let removal = Event {
                        position,
                        key: key.as_deref().map(str::to_owned),
                        value: None,
                        file: None,
                    };
                    position = position.next();
                    removal
                });
                let batch = Batch {
                    topic: topic.clone(),
                    by: by.clone(),
                    time,
                    cause: None,
                    events: removals.collect(),
                };
                self.write(&mut failed, &batch)?;
            }
            let mut state = self.state.write();
            for position in events {
                state.delete(&topic, position);
            }
        }
        let spent = self.state.read().is_spent();
        if spent {
            self.rewrite(&mut failed)?;
        }
        Ok(())
    }

    /// Returns the page of `topic`, or of its key `key` alone, that begins at `start`: empty where
    /// the topic has no event there.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Elsewhere`] for a start after a position that is not of this database, and
    /// [`Unreadable::Damaged`] or the disk's error where the file cannot be read.
    pub(crate) fn page(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> Result<Page, Error> {
        let (file, frames, next, last) = {
            let state = self.state.read();
            let after = match start {
                Start::All | Start::Newest => Position::ZERO,
                Start::After(after) => after,
            };
            let (before, begun) = state.opened;
            if after > state.last || (after > before && after < begun) {
                return Err(Error::Elsewhere(after));
            }
            let mut chosen = Vec::new();
            let mut next = state.last;
            let mut last = true;
            if let Some(topic) = state.topics.get(topic) {
                let events = topic
                    .events
                    .range((Bound::Excluded(after), Bound::Unbounded));
                let mut bytes = 0;
                for (position, kept) in events {
                    let other = key.is_some_and(|key| kept.key.as_deref() != Some(key));
                    let old = || kept.value.is_none() || !topic.is_newest(*position, kept);
                    if other || (start == Start::Newest && old()) {
                        continue;
                    }
                    if chosen.len() == PAGE || bytes >= PAGE_BYTES {
                        last = false;
                        break;
                    }
                    bytes += kept.value.unwrap_or(0);
                    chosen.push((*position, kept.frame, state.frames[&kept.frame].bytes));
                }
                if !last {
                    next = (chosen.last()).map_or(after, |(position, ..)| *position);
                }
            }
            (Arc::clone(&state.file), chosen, next, last)
        };
        let events = records(&file, &frames)?;
        Ok(Page { events, next, last })
    }

    /// Returns the file of the event of `topic` at `position`, if the event is kept and has one.
    pub(crate) fn file(&self, topic: &TopicName, position: Position) -> Option<File> {
        let state = self.state.read();
        state.topics.get(topic)?.events.get(&position)?.file
    }

    /// Returns whether a kept event names the file `hash`.
    pub(crate) fn names(&self, hash: &Hash) -> bool {
        self.state.read().files.contains_key(hash)
    }
}

/// What the retention of a topic deletes at a time.
struct Expired {
    /// The events, by position.
    events: Vec<Position>,
    /// The keys whose newest value is among them.
    removed: Vec<Option<Arc<str>>>,
}

/// Returns what `retention` deletes of `topic` at `time`.
fn expired(topic: &Topic, retention: Retention, time: u64) -> Expired {
    let mut expired = Expired {
        events: Vec::new(),
        removed: Vec::new(),
    };
    let begins = match retention {
        Retention::Forever => return expired,
        Retention::Compact => None,
        Retention::Period(seconds) => Some(time.saturating_sub(seconds.saturating_mul(1000))),
    };
    for (position, kept) in &topic.events {
        let newest = topic.is_newest(*position, kept);
        match begins {
            Some(begins) if kept.time >= begins => break,
            None if newest => continue,
            Some(_) | None => {}
        }
        expired.events.push(*position);
        if newest && kept.value.is_some() {
            expired.removed.push(kept.key.clone());
        }
    }
    expired
}

/// Reads the events that `chosen` names from `file`: each its position, and where the frame that
/// holds it begins and its bytes.
fn records(file: &fs::File, chosen: &[(Position, u64, u64)]) -> Result<Vec<Record>, Error> {
    let mut records = Vec::with_capacity(chosen.len());
    for of_frame in chosen.chunk_by(|(_, one, _), (_, other, _)| one == other) {
        let (_, at, bytes) = of_frame[0];
        let batch = batch(file, at, bytes)?;
        let mut wanted = of_frame.iter().map(|(position, ..)| *position).peekable();
        for event in batch.events {
            if wanted.next_if_eq(&event.position).is_none() {
                continue;
            }
            records.push(Record {
                position: event.position,
                key: event.key,
                value: event.value,
                file: event.file,
                by: batch.by.clone(),
                time: batch.time,
                cause: batch.cause,
            });
        }
    }
    Ok(records)
}

/// Returns the number of `bytes`.
fn size(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).expect("a length fits a u64")
}

/// Returns `value` as a frame.
fn frame(value: &impl Serialize) -> Vec<u8> {
    let mut bytes = schema::encode(value);
    let hash = blake3::hash(&bytes);
    bytes.extend_from_slice(&hash.as_bytes()[..CHECK]);
    let mut frame = cobs::encode_vec(&bytes);
    frame.push(0);
    frame
}

/// Returns the encoded value of `frame`, or `None` if it is not whole.
fn opened(frame: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = cobs::decode_vec(frame.strip_suffix(&[0])?).ok()?;
    let value = bytes.len().checked_sub(CHECK)?;
    let hash = blake3::hash(&bytes[..value]);
    let whole = bytes[value..] == hash.as_bytes()[..CHECK];
    bytes.truncate(value);
    whole.then_some(bytes)
}

/// Returns the value of the frame that begins at `at`, whose bytes are `value`.
fn decoded<T: DeserializeOwned>(at: u64, value: &[u8]) -> Result<T, Error> {
    Ok(schema::decode(value).map_err(|_| Unreadable::Damaged(at))?)
}

/// Reads the frame of `bytes` bytes that begins at `at` in `file`, and returns it and its encoded
/// value.
fn encoded(file: &fs::File, at: u64, bytes: u64) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let mut frame = vec![0; usize::try_from(bytes).expect("a frame was in memory")];
    blocking(|| file.read_exact_at(&mut frame, at))?;
    let value = opened(&frame).ok_or(Unreadable::Damaged(at))?;
    Ok((frame, value))
}

/// Reads the batch whose frame of `bytes` bytes begins at `at` in `file`.
fn batch(file: &fs::File, at: u64, bytes: u64) -> Result<Batch, Error> {
    let (_, value) = encoded(file, at, bytes)?;
    decoded(at, &value)
}

/// Returns the state of the file `events` as `file` holds it, up to its first frame that is not
/// whole.
///
/// # Errors
///
/// Returns [`Unreadable::Damaged`] where a whole frame follows one that is not, or the events are
/// not in order, [`Unreadable::Format`], and the disk's error.
fn read(file: fs::File) -> Result<State, Error> {
    let mut frames = BufReader::with_capacity(1 << 20, file.try_clone()?);
    let mut state = None;
    let mut file = Some(file);
    let mut torn = None;
    let mut at = 0;
    let mut previous = Position::ZERO;
    let mut frame = Vec::new();
    while frames.read_until(0, &mut frame)? > 0 {
        let begins = at;
        at += size(&frame);
        let value = opened(&frame);
        frame.clear();
        let Some(value) = value else {
            torn.get_or_insert(begins);
            continue;
        };
        if let Some(torn) = torn {
            return Err(Unreadable::Damaged(torn).into());
        }
        let Some(state) = &mut state else {
            let format: u32 = (postcard::take_from_bytes(&value))
                .map_err(|_| Unreadable::Damaged(begins))?
                .0;
            if format != FORMAT {
                return Err(Unreadable::Format(format).into());
            }
            let file = file.take().expect("the head is read once");
            state = Some(State::new(file, decoded(begins, &value)?, at));
            continue;
        };
        let batch: Batch = decoded(begins, &value)?;
        for event in &batch.events {
            if event.position <= previous {
                return Err(Unreadable::Damaged(begins).into());
            }
            previous = event.position;
        }
        state.add(&batch, at - begins);
    }
    Ok(state.ok_or(Unreadable::Damaged(0))?)
}

/// Writes `head` and `batches` to the file `events.new` in `directory`, and returns its state once
/// the disk holds it. Leaves nothing of a file that it cannot finish, which on a full disk is all
/// the room there was.
///
/// # Errors
///
/// Returns the errors of [`fill`], and the disk's.
fn write(
    directory: &Path,
    head: Head,
    batches: impl Iterator<Item = Result<Batch, Error>>,
) -> Result<State, Error> {
    let path = directory.join("events.new");
    fill(&path, head, batches).inspect_err(|_| drop(fs::remove_file(&path)))
}

/// Names the file `events.new` in `directory` `events`, in place of the one there if there is one.
///
/// # Errors
///
/// Returns the disk's error, after which `events` may be either.
fn name(directory: &Path) -> io::Result<()> {
    disk::rename(&directory.join("events.new"), &directory.join("events"))
}

/// Writes `head` and `batches` to the file `path`, and returns its state once the disk holds it.
///
/// # Errors
///
/// Returns the first error of `batches`, and the disk's.
fn fill(
    path: &Path,
    head: Head,
    batches: impl Iterator<Item = Result<Batch, Error>>,
) -> Result<State, Error> {
    let file = disk::create(path)?;
    let mut writer = BufWriter::with_capacity(1 << 20, file.try_clone()?);
    let head_frame = frame(&head);
    writer.write_all(&head_frame)?;
    let mut state = State::new(file, head, size(&head_frame));
    for batch in batches {
        let batch = batch?;
        let frame = frame(&batch);
        writer.write_all(&frame)?;
        state.add(&batch, size(&frame));
    }
    writer.flush()?;
    disk::sync(&state.file)?;
    Ok(state)
}

#[cfg(test)]
mod model;

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::os::unix::fs::MetadataExt as _;

    use expect_test::expect;
    use schema::test::alice;

    use super::*;
    use crate::disk::cut;

    const NOTES: TopicName = TopicName::from_static("test.notes.v1");

    /// Returns a put of `value` as the newest value of `key`.
    fn note(key: &str, value: impl Into<Vec<u8>>) -> Put {
        Put {
            key: Some(key.to_owned()),
            value: Some(value.into()),
            file: None,
            expected: None,
        }
    }

    /// Appends `puts` to [`NOTES`] at time 1000.
    fn append(store: &Store, puts: Vec<Put>) -> Result<Appended, Error> {
        store.append(alice(), 1000, &NOTES, puts, None)
    }

    /// Applies the retention `retention` to `store` at time 1000.
    fn retain(store: &Store, retention: Retention) -> Result<(), Error> {
        store.retain(&alice(), 1000, |_| retention)
    }

    /// Returns each value that the store in `directory`, opened, holds of [`NOTES`], in order.
    fn values(directory: &Path) -> Vec<Vec<u8>> {
        let store = Store::open(directory, 1000).expect("the store opens");
        let (mut values, mut start) = (Vec::new(), Start::All);
        loop {
            let page = store.page(&NOTES, None, start).expect("a page");
            values.extend(page.events.into_iter().filter_map(|event| event.value));
            if page.last {
                return values;
            }
            start = Start::After(page.next);
        }
    }

    /// Returns a directory whose store holds the notes 0 to 3, one append each, and the file.
    fn noted() -> (tempfile::TempDir, Vec<u8>) {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path(), 0).expect("the store opens");
        for value in 0..4 {
            let appended = append(&store, vec![note("a", [value])]);
            assert_matches!(appended, Ok(Ok(_)));
        }
        let file = fs::read(directory.path().join("events")).expect("the file");
        (directory, file)
    }

    /// Returns the state of a file of `bytes`, which is not synced.
    fn state(bytes: &[u8]) -> Result<State, Error> {
        let file = tempfile::tempfile()?;
        file.write_all_at(bytes, 0)?;
        read(file)
    }

    #[test]
    fn a_page_ends_at_256_events_or_a_mebibyte_and_the_next_begins_after_it() {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path(), 0).expect("the store opens");
        let small = append(&store, (0..256).map(|_| note("small", [0])).collect());
        let small = small.expect("appended").expect("no conflict");
        let large = vec![0; 400 << 10];
        let large = append(&store, vec![note("large", large); 4]);
        let large = large.expect("appended").expect("no conflict");
        let mut start = Start::All;
        let mut pages = Vec::new();
        loop {
            let page = store.page(&NOTES, None, start).expect("a page");
            pages.push((page.events[0].position, page.events.len(), page.last));
            if page.last {
                assert_eq!(page.next, *store.stored().borrow());
                break;
            }
            start = Start::After(page.next);
        }
        let fourth = Position::from(u64::from(large) + 3);
        assert_eq!(
            pages,
            [(small, 256, false), (large, 3, false), (fourth, 1, true)]
        );
    }

    #[test]
    fn a_page_of_the_newest_holds_each_keys_value_and_no_removal() {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path(), 0).expect("the store opens");
        let removal = Put {
            value: None,
            ..note("b", [])
        };
        let puts = vec![note("a", [1]), note("b", [2]), note("a", [3]), removal];
        assert_matches!(append(&store, puts), Ok(Ok(_)));
        let newest = |key| {
            let page = store.page(&NOTES, key, Start::Newest).expect("a page");
            let events = page.events.into_iter();
            events.map(|event| event.value).collect::<Vec<_>>()
        };
        assert_eq!(newest(None), [Some(vec![3])]);
        assert_eq!(newest(Some("b")), []);
    }

    #[test]
    fn a_file_cut_short_anywhere_opens_with_each_event_before_the_cut() {
        let (directory, file) = noted();
        let path = directory.path().join("events");
        let ends: Vec<usize> = (file.iter().enumerate())
            .filter(|(_, byte)| **byte == 0)
            .map(|(at, _)| at + 1)
            .collect();
        for torn in [&b""[..], b"\x01", b"torn\0", b"\0\0"] {
            for length in ends[0]..=file.len() {
                let bytes = [&file[..length], torn].concat();
                let read = state(&bytes).expect("the file is read");
                // A 0 after a frame that lacks only its last byte, which is one, makes it whole.
                let whole = |end: &&usize| bytes.starts_with(&file[..**end]);
                let whole = ends[1..].iter().filter(whole).count();
                assert_eq!(read.frames.len(), whole, "{length} {torn:?}");
            }
            fs::write(&path, [&file[..file.len() - 2], torn].concat()).expect("written");
            let store = Store::open(directory.path(), 1000).expect("the store opens");
            assert_matches!(append(&store, vec![note("a", [9])]), Ok(Ok(_)));
            assert_eq!(values(directory.path()), [[0], [1], [2], [9]], "{torn:?}");
            let written = fs::read(&path).expect("the file is there");
            let end = state(&written).expect("the file is read").end;
            assert_eq!(
                end,
                written.len() as u64,
                "nothing follows the last frame: {torn:?}"
            );
        }
    }

    #[test]
    fn a_file_written_again_holds_in_as_many_bytes_each_event_the_one_before_did() {
        let (directory, before) = noted();
        let store = Store::open(directory.path(), u64::from(u32::MAX)).expect("the store opens");
        cut::fail(0);
        assert_matches!(append(&store, vec![note("a", [4])]), Err(Error::Io(_)));
        cut::succeed();
        assert_matches!(append(&store, vec![note("a", [5])]), Ok(Ok(_)));
        let path = directory.path().join("events");
        let after = fs::read(&path).expect("the file");
        assert_ne!(after[..before.len()], before);
        fs::write(&path, &after[..before.len()]).expect("written");
        assert_eq!(values(directory.path()), [[0], [1], [2], [3]]);
    }

    #[test]
    fn a_directory_with_files_and_no_events_is_refused() {
        let (directory, _) = noted();
        Files::open(directory.path()).expect("opened");
        fs::remove_file(directory.path().join("events")).expect("removed");
        let opened = Store::open(directory.path(), 1000);
        assert_matches!(opened, Err(Error::Unreadable(Unreadable::Missing)));
    }

    #[test]
    fn a_file_damaged_before_its_last_events_is_refused() {
        let (_, file) = noted();
        let mut ends = file.iter().enumerate().filter(|(_, byte)| **byte == 0);
        let (third, _) = ends.nth(2).expect("five frames");
        for at in 0..=third {
            let mut damaged = file.clone();
            damaged[at] ^= 0x01;
            assert_matches!(
                state(&damaged).err(),
                Some(Error::Unreadable(Unreadable::Damaged(_))),
                "{at}"
            );
        }
    }

    #[test]
    fn a_file_of_another_format_is_refused() {
        let directory = tempfile::tempdir().expect("a directory");
        let head = frame(&(FORMAT + 1, "another"));
        fs::write(directory.path().join("events"), head).expect("written");
        let opened = Store::open(directory.path(), 1000);
        assert_matches!(opened, Err(Error::Unreadable(Unreadable::Format(2))));
    }

    #[test]
    fn a_format_is_one_layout_of_the_file() {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path(), 0).expect("the store opens");
        let put = Put {
            file: Some(File {
                hash: Hash::of(b"file"),
                size: 4,
            }),
            ..note("a", [1])
        };
        let cause = Some(Position::from(7));
        let appended = store.append(alice(), 1000, &NOTES, vec![put], cause);
        assert_matches!(appended, Ok(Ok(_)));
        let file = fs::read(directory.path().join("events")).expect("the file");
        // A change of this is a new `FORMAT`.
        expect!["50daf9614aca844f363e75b32e0e698be82a16c404ab18be5823b76d1e5682f7"]
            .assert_eq(&blake3::hash(&file).to_string());
    }

    #[test]
    fn a_write_that_fails_at_any_step_loses_no_acknowledged_event() {
        cut::record();
        // The steps of the append after one that failed, which writes the file again first, and those
        // of the retention that does.
        for step in 0..3 {
            let (directory, _) = noted();
            let store = Store::open(directory.path(), 1000).expect("the store opens");
            cut::fail(0);
            assert_matches!(append(&store, vec![note("a", [4])]), Err(Error::Io(_)));
            cut::fail(step);
            assert_matches!(append(&store, vec![note("a", [5])]), Err(Error::Io(_)));
            assert!(!directory.path().join("events.new").exists(), "{step}");
            cut::succeed();
            assert_matches!(append(&store, vec![note("a", [6])]), Ok(Ok(_)));
            let mut expected: Vec<Vec<u8>> = (0..4).map(|value| vec![value]).collect();
            expected.push(vec![6]);
            assert_eq!(values(directory.path()), expected, "{step}");
            let left = tempfile::tempdir().expect("a directory");
            cut::power(directory.path(), left.path());
            assert_eq!(values(left.path()), expected, "{step}");
        }
        for step in 0..2 {
            let directory = tempfile::tempdir().expect("a directory");
            let store = Store::open(directory.path(), 0).expect("the store opens");
            for value in 0..3 {
                let large = vec![value; 1 << 20];
                assert_matches!(append(&store, vec![note("a", large)]), Ok(Ok(_)));
            }
            cut::fail(step);
            assert_matches!(retain(&store, Retention::Compact), Err(Error::Io(_)));
            cut::succeed();
            assert_matches!(append(&store, vec![note("b", [3])]), Ok(Ok(_)));
            let left = tempfile::tempdir().expect("a directory");
            cut::power(directory.path(), left.path());
            for directory in [directory.path(), left.path()] {
                // A deleted event is there until the file is written again.
                let values = values(directory);
                assert!(values.ends_with(&[vec![2; 1 << 20], vec![3]]), "{step}");
            }
        }
    }

    #[test]
    fn an_event_whose_sync_failed_is_on_the_disk_once_another_is_appended_to_the_opened_store() {
        cut::record();
        // A disk that is full while the store is opened refuses to write the event again.
        for full in [false, true] {
            let (directory, _) = noted();
            let store = Store::open(directory.path(), 1000).expect("the store opens");
            cut::fail(0);
            assert_matches!(append(&store, vec![note("a", [4])]), Err(Error::Io(_)));
            drop(store);
            assert_matches!(Store::open(directory.path(), 1000), Err(Error::Io(_)));
            cut::succeed();
            cut::full(full);
            let store = Store::open(directory.path(), 1000).expect("the store opens");
            cut::full(false);
            assert_matches!(append(&store, vec![note("a", [5])]), Ok(Ok(_)));
            let left = tempfile::tempdir().expect("a directory");
            cut::power(directory.path(), left.path());
            assert_eq!(
                values(left.path()),
                [[0], [1], [2], [3], [4], [5]],
                "{full}"
            );
        }
    }

    #[test]
    fn a_full_disk_refuses_an_append_and_leaves_the_file_as_it_is() {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path(), 0).expect("the store opens");
        for value in 0..3 {
            let large = vec![value; 1 << 20];
            assert_matches!(append(&store, vec![note("a", large)]), Ok(Ok(_)));
        }
        let path = directory.path().join("events");
        let file = || {
            let metadata = fs::metadata(&path).expect("the file");
            (metadata.ino(), metadata.len())
        };
        let before = file();
        cut::full(true);
        assert_matches!(append(&store, vec![note("b", [3])]), Err(Error::Io(_)));
        assert_matches!(retain(&store, Retention::Compact), Err(Error::Io(_)));
        assert_eq!(file(), before);
        cut::full(false);
        assert_matches!(append(&store, vec![note("b", [4])]), Ok(Ok(_)));
        let (inode, length) = file();
        assert_eq!(inode, before.0, "the file is not written again");
        assert!(length > before.1);
    }

    #[test]
    fn a_file_mostly_of_deleted_events_is_written_again_without_them() {
        let directory = tempfile::tempdir().expect("a directory");
        let store = Store::open(directory.path(), 0).expect("the store opens");
        let size = || {
            fs::metadata(directory.path().join("events"))
                .expect("the file")
                .len()
        };
        for value in 0..8 {
            let large = vec![value; 1 << 19];
            assert_matches!(append(&store, vec![note("a", large)]), Ok(Ok(_)));
            retain(&store, Retention::Compact).expect("retained");
            assert!(size() <= SPARE + (2 << 19), "{} bytes", size());
        }
        let last = *store.stored().borrow();
        drop(store);
        assert_eq!(values(directory.path()).pop(), Some(vec![7; 1 << 19]));
        let store = Store::open(directory.path(), 0).expect("the store opens");
        assert_eq!(*store.stored().borrow(), last, "positions go on");
    }

    #[test]
    fn a_position_of_the_database_that_an_older_copy_is_of_is_not_the_copys() {
        let (directory, file) = noted();
        let original = Store::open(directory.path(), 1000).expect("the store opens");
        let shared = *original.stored().borrow();
        let lost = append(&original, vec![note("a", [4]), note("a", [5])]);
        let lost = lost.expect("appended").expect("no conflict").next();
        let copy = tempfile::tempdir().expect("a directory");
        fs::write(copy.path().join("events"), file).expect("written");
        let copy = Store::open(copy.path(), 2000).expect("the copy opens");
        let after = |position| copy.page(&NOTES, None, Start::After(position));
        assert_matches!(after(lost), Err(Error::Elsewhere(position)) if position == lost);
        let begun = *copy.stored().borrow();
        assert_matches!(after(begun), Ok(page) if page.next == begun);
        let appended = append(&copy, vec![note("a", [6])]);
        assert_matches!(appended, Ok(Ok(position)) if position == begun.next());
        assert_matches!(after(lost), Err(Error::Elsewhere(_)));
        assert_matches!(after(begun), Ok(page) if page.events.len() == 1);
        assert_matches!(after(begun.next().next()), Err(Error::Elsewhere(_)));
        assert!(lost > shared);
    }
}
