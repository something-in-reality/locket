//! The database: topics of events, each of which may have a file of any size. It is the native
//! component `database` ([`kernel::Native`]) of the one host that `components.database.hosts`
//! names, and answers `locket:database/read` and `locket:database/write`. A component on another
//! host reaches it as it reaches any component: its kernel sends the call to the host that runs
//! `database`. It answers each caller for the caller's own topics alone ([`Declaration::owns`]).
//!
//! An event has a position, a key, a value, a file, who wrote it, a time, and the event that caused
//! it. A key's newest event is its value, and a removal is an event. Each topic keeps its events
//! forever, for a period, or as the newest of each key ([`Retention`]).
//!
//! | In the component's directory | |
//! |---|---|
//! | `events` | every event kept, in one file that grows or is replaced whole (`store`) |
//! | `files/<hash>` | the files of events (`files`) |
//! | `staging` | the files of appends in progress |
//!
//! One process has the directory open at a time: it is locked until it is closed.
//!
//! An append is acknowledged once its events and files are on the disk. The directory may be copied
//! while the database writes to it, file by file, in any order and however slowly: a copy opens with
//! every event acknowledged before it began, and the files of those events. That copy is the backup,
//! and is restored as the directory of a lost database.
//!
//! Where the directory cannot be opened, the log, the component's state and the `retry` that
//! answers every call say why, and it is opened again after a wait. Where the disk takes no event,
//! as a full one does, the log says so once until it takes one, and the database opens and is read
//! as before.

use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use backon::BackoffBuilder as _;
use futures::future::BoxFuture;
use kernel::{Handle, Message, blocking};
use parking_lot::Mutex;
use schema::database::{Append, File, Next, Page, Position, Put, ReadFile, Start};
use schema::declaration::Declaration;
use schema::kernel::{Ended, State};
use schema::{Caller, Interface, Placement, Request, Retention, TopicName, native};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

mod admit;
mod disk;
mod error;
mod files;
mod store;

#[cfg(any(test, feature = "test-utils"))]
pub use disk::cut;
use error::Error;
use files::{Contents, Files};
use store::{Appended, Store};

/// How long a read waits for an event before it answers with an empty page.
const WAIT: Duration = Duration::from_secs(60);

/// How often the topics' retention is applied.
const RETAIN: Duration = Duration::from_secs(60);

/// How often the files that no event names are looked for.
const SWEEP: Duration = Duration::from_secs(60 * 60);

/// The waits between attempts to open the directory: 1 s, doubling to a minute, without end.
const WAITS: backon::ExponentialBuilder = backon::ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(60))
    .without_max_times();

/// The database of one kernel, open while the declaration places it on the kernel's host. The
/// kernel creates it as it starts ([`kernel::Builder::native`]).
pub struct Database {
    shared: Arc<Shared>,
    /// The task that opens and closes it, and applies the topics' retention.
    keeping: Mutex<Option<AbortOnDropHandle<()>>>,
}

impl fmt::Debug for Database {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Database")
            .field("host", self.shared.kernel.host())
            .finish_non_exhaustive()
    }
}

/// What the task and the calls share.
struct Shared {
    kernel: Handle,
    /// The directory, while it is open.
    open: watch::Sender<Option<Arc<Open>>>,
    state: watch::Sender<State>,
    /// Whether the log says that the disk takes no event, and no append has succeeded since.
    failed: AtomicBool,
}

/// The database's directory, opened.
#[derive(Debug)]
struct Open {
    store: Store,
    files: Files,
    /// The directory, locked until the store and the files are dropped.
    _lock: std::fs::File,
}

impl Open {
    /// Opens `directory` at `time`, which nothing else has open. A new one gets its events before
    /// the directory of its files, so one with files and no events is not whole.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Lock`] while something else has it open, the errors of [`Store::open`], and
    /// the disk's.
    fn new(directory: &Path, time: u64) -> Result<Open, Error> {
        let lock = std::fs::File::open(directory)?;
        lock.try_lock()?;
        Ok(Open {
            store: Store::open(directory, time)?,
            files: Files::open(directory)?,
            _lock: lock,
        })
    }

    /// Applies the retention of the topics of `declaration` at `time`, as `by`, and, if `sweep`,
    /// deletes the files that no event names.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Store::retain`], and the disk's.
    fn retain(
        &self,
        by: &Caller,
        time: u64,
        declaration: &Declaration,
        sweep: bool,
    ) -> Result<(), Error> {
        let topics = declaration.topics();
        let retention = |topic: &TopicName| {
            let listed = topics.get(topic).copied();
            listed.unwrap_or(Retention::Forever)
        };
        self.store.retain(by, time, retention)?;
        if sweep {
            self.files.sweep(time, |hash| self.store.names(hash))?;
        }
        Ok(())
    }
}

impl Database {
    /// Returns the database of the kernel that `kernel` reaches.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub fn new(kernel: Handle) -> Database {
        let shared = Arc::new(Shared {
            kernel,
            open: watch::Sender::new(None),
            state: watch::Sender::new(State::Loading),
            failed: AtomicBool::new(false),
        });
        let keeping = tokio::spawn(keep(Arc::downgrade(&shared)));
        Database {
            shared,
            keeping: Mutex::new(Some(AbortOnDropHandle::new(keeping))),
        }
    }
}

impl kernel::Native for Database {
    fn handle(
        &self,
        from: Caller,
        interface: &Interface,
        function: &str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>> {
        let shared = Arc::clone(&self.shared);
        let (interface, function) = (interface.clone(), function.to_owned());
        Box::pin(async move { shared.answer(from, interface, function, message).await })
    }

    fn state(&self) -> watch::Receiver<State> {
        self.shared.state.subscribe()
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        drop(self.keeping.lock().take());
        self.shared.open.send_replace(None);
        Box::pin(std::future::ready(()))
    }
}

/// Returns whether a call of `function` of `interface` is an `R`.
fn is<R: Request>(interface: &Interface, function: &str) -> bool {
    R::INTERFACE.serves(interface) && R::FUNCTION == function
}

impl Shared {
    /// Answers `message`, the call by `by` of `function` of `interface`, which the kernel admitted.
    async fn answer(
        &self,
        by: Caller,
        interface: Interface,
        function: String,
        message: Message,
    ) -> schema::Result<Message> {
        if is::<Append>(&interface, &function) {
            let Append { topic, puts, cause } = schema::decode(&message.value)?;
            let puts = filed(puts, message.streams)?;
            let topic = self.owned(&by, &topic)?;
            let appended = self.append(by, &topic, puts, cause).await;
            match &appended {
                Ok(_) => self.failed.store(false, Ordering::Relaxed),
                Err(error @ Error::Io(_)) => self.warn(error),
                Err(_) => {}
            }
            Ok(Message::from(schema::encode(&appended?)))
        } else if is::<Next>(&interface, &function) {
            let Next { topic, key, start } = schema::decode(&message.value)?;
            let topic = self.owned(&by, &topic)?;
            let page = self.next(&topic, key.as_deref(), start).await?;
            Ok(Message::from(schema::encode(&page)))
        } else if is::<ReadFile>(&interface, &function) {
            let ReadFile { topic, position } = schema::decode(&message.value)?;
            let topic = self.owned(&by, &topic)?;
            Ok(Message {
                value: schema::encode(&()),
                streams: vec![self.file(&topic, position)?],
            })
        } else {
            Err(Error::Unhandled {
                interface,
                function,
            }
            .into())
        }
    }

    /// Returns the topic named `topic`, which is `by`'s. Every call asks this before it reads or
    /// writes one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Foreign`] if it is not, [`Error::Closed`] while the kernel has no
    /// declaration to say, and the error of parsing the name.
    fn owned(&self, by: &Caller, topic: &str) -> schema::Result<TopicName> {
        let topic: TopicName = topic.parse()?;
        let declaration = self.kernel.declarations().borrow().clone();
        let declaration = declaration.ok_or(Error::Closed)?;
        if !declaration.owns(by, &topic) {
            let by = by.clone();
            return Err(Error::Foreign { topic, by }.into());
        }
        Ok(topic)
    }

    /// Returns the directory, if it is open.
    ///
    /// # Errors
    ///
    /// Returns the error of [`Shared::closed`] if it is not.
    fn open(&self) -> Result<Arc<Open>, Error> {
        self.open.borrow().clone().ok_or_else(|| self.closed())
    }

    /// Returns why the directory is not open: [`Error::Unopened`] if it did not open, and
    /// [`Error::Closed`] otherwise.
    fn closed(&self) -> Error {
        match &*self.state.borrow() {
            State::Restarting(Ended::State(report)) => Error::Unopened(report.clone()),
            _ => Error::Closed,
        }
    }

    /// Logs `error`, with which an append or the retention failed while the directory is open: the
    /// disk's once until an append succeeds. The writers try again without a word, and the status
    /// that would say so is an event too.
    fn warn(&self, error: &Error) {
        let report = self.report(error);
        if !matches!(error, Error::Io(_)) {
            tracing::warn!("{report}");
        } else if !self.failed.swap(true, Ordering::Relaxed) {
            tracing::warn!("{report}; no event is kept until the disk takes one");
        }
    }

    /// Returns `error` and its sources on one line, after the directory.
    fn report(&self, error: &Error) -> String {
        let directory = self.kernel.directory().display();
        format!("`{directory}`: {}", schema::Report::new(error))
    }

    /// Returns the kernel's time, in milliseconds since the Unix epoch.
    fn now(&self) -> u64 {
        let time = (self.kernel.now().duration_since(SystemTime::UNIX_EPOCH)).unwrap_or_default();
        u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
    }

    /// Appends `puts` to `topic` by `by`, their files before their events.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Shared::open`], [`Error::Closed`] where the directory closes while
    /// the files arrive, and the errors of [`admit::append`], [`Files::stage`] and
    /// [`Store::append`].
    async fn append(
        &self,
        by: Caller,
        topic: &TopicName,
        puts: Vec<Put<Contents>>,
        cause: Option<Position>,
    ) -> Result<Appended, Error> {
        admit::append(&by, topic, &puts)?;
        let open = self.open()?;
        let mut staged = Vec::with_capacity(puts.len());
        for put in puts {
            let mut contents = None;
            let put = put.map_file(|file| contents = Some(file));
            let file = match contents {
                Some(contents) => Some(open.files.stage(contents).await?),
                None => None,
            };
            staged.push((put, file));
        }
        blocking(|| {
            // Held while it writes: a directory that closes and opens again has another store, and
            // one file never has two writers.
            let now = self.open.borrow();
            if !now.as_ref().is_some_and(|now| Arc::ptr_eq(now, &open)) {
                return Err(Error::Closed);
            }
            let mut puts = Vec::with_capacity(staged.len());
            for (put, staged) in &staged {
                let file = (staged.as_ref().map(|staged| open.files.keep(staged))).transpose()?;
                puts.push(Put {
                    key: put.key.clone(),
                    value: put.value.clone(),
                    file,
                    expected: put.expected,
                });
            }
            open.store.append(by, self.now(), topic, puts, cause)
        })
    }

    /// Returns the next page of `topic`, or of its key `key` alone, from `start`. After a position,
    /// it waits up to [`WAIT`] for an event, and less where the kernel applies another declaration,
    /// which may not admit the reader.
    ///
    /// # Errors
    ///
    /// Returns the error of [`Shared::closed`] if the directory is closed, [`Error::Closed`] once
    /// it closes, and the errors of [`Store::page`].
    async fn next(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        mut start: Start,
    ) -> Result<Page, Error> {
        let mut open = self.open.subscribe();
        let mut declarations = self.kernel.declarations();
        declarations.mark_unchanged();
        let directory = open.borrow_and_update().clone();
        let directory = directory.ok_or_else(|| self.closed())?;
        let mut stored = directory.store.stored();
        let waited = tokio::time::sleep(WAIT);
        tokio::pin!(waited);
        loop {
            stored.mark_unchanged();
            let page = directory.store.page(topic, key, start)?;
            if !page.events.is_empty() || !matches!(start, Start::After(_)) {
                return Ok(page);
            }
            start = Start::After(page.next);
            tokio::select! {
                biased;
                _ = open.changed() => return Err(Error::Closed),
                Ok(()) = stored.changed() => {}
                changed = declarations.changed() => {
                    return changed.map(|()| page).map_err(|_| Error::Closed);
                }
                () = &mut waited => return Ok(page),
            }
        }
    }

    /// Returns the bytes of the file of the event of `topic` at `position`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Shared::open`], [`Error::Fileless`], and the disk's error.
    fn file(&self, topic: &TopicName, position: Position) -> Result<Contents, Error> {
        let open = self.open()?;
        let read = open.store.file(topic, position);
        let read = read.map(|File { hash, .. }| open.files.read(hash));
        let fileless = || Error::Fileless {
            topic: topic.clone(),
            position,
        };
        read.transpose()?.flatten().ok_or_else(fileless)
    }
}

/// Returns `puts` with the file of each that has one: the next of `streams`, in order.
///
/// # Errors
///
/// Returns [`Error::Streamless`] where a put with a file has no stream.
fn filed(puts: Vec<Put<()>>, streams: Vec<Contents>) -> Result<Vec<Put<Contents>>, Error> {
    let mut streams = streams.into_iter();
    let filed = |put: Put<()>| {
        let has = put.file.is_some();
        let stream = has.then(|| streams.next().ok_or(Error::Streamless));
        let stream = stream.transpose()?;
        Ok(put.map_file(|()| stream.expect("a put with a file has a stream")))
    };
    puts.into_iter().map(filed).collect()
}

/// Opens the database `shared` while a declaration places it on its kernel's host, and applies the
/// topics' retention as it opens and each [`RETAIN`] after. Returns once the kernel is dropped.
async fn keep(shared: Weak<Shared>) {
    let Some(mut declarations) = shared.upgrade().map(|shared| shared.kernel.declarations()) else {
        return;
    };
    let mut waits = WAITS.build();
    let mut swept = None;
    loop {
        let declaration = declarations.borrow_and_update().clone();
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let host = shared.kernel.host();
        let placed = declaration.filter(|declaration| declaration.database == *host);
        let mut wait = RETAIN;
        if let Some(declaration) = placed {
            let due = swept.is_none_or(|swept: tokio::time::Instant| swept.elapsed() >= SWEEP);
            match blocking(|| shared.kept(&declaration, due)) {
                Ok(()) => {
                    waits = WAITS.build();
                    if due {
                        swept = Some(tokio::time::Instant::now());
                    }
                }
                Err(error) => {
                    if shared.open.borrow().is_some() {
                        shared.warn(&error);
                    } else {
                        let report = shared.report(&error);
                        tracing::warn!("{report}");
                        let restarting = State::Restarting(Ended::State(report));
                        shared.state.send_replace(restarting);
                    }
                    wait = waits.next().expect("the waits are without end");
                }
            }
        } else if shared.open.send_replace(None).is_some() {
            shared.state.send_replace(State::Loading);
        }
        drop(shared);
        tokio::select! {
            changed = declarations.changed() => if changed.is_err() {
                return;
            },
            () = tokio::time::sleep(wait) => {}
        }
    }
}

impl Shared {
    /// Opens the directory if it is closed, and applies the retention of the topics of
    /// `declaration` to it ([`Open::retain`]). No call reads it before the retention is applied or
    /// fails: where the disk is full, the events are there to read, and some of them are older than
    /// their topic keeps.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Open::new`], after which the directory is closed, and those of
    /// [`Open::retain`], after which it is open.
    fn kept(&self, declaration: &Declaration, sweep: bool) -> Result<(), Error> {
        let opened = self.open.borrow().clone();
        let open = match &opened {
            Some(open) => Arc::clone(open),
            None => {
                let directory = self.kernel.directory();
                std::fs::create_dir_all(directory)?;
                disk::list(directory.parent().expect("it is in the kernel's directory"))?;
                Arc::new(Open::new(directory, self.now())?)
            }
        };
        let by = Caller::Component(Placement {
            component: native::DATABASE,
            host: self.kernel.host().clone(),
        });
        let retained = open.retain(&by, self.now(), declaration, sweep);
        if opened.is_none() {
            self.open.send_replace(Some(open));
            self.state.send_replace(State::Running);
        }
        retained
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeSet;
    use std::fs;
    use std::io::{self, Read as _, Write as _};
    use std::os::unix::fs::MetadataExt as _;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use bytes::Bytes;
    use futures::StreamExt as _;
    use futures::executor::block_on;
    use futures::stream;
    use identity::{Credential, EndpointId, Names};
    use kernel::{Directories, Kernel, Native as _};
    use parking_lot::Mutex;
    use schema::certificate::Certificate;
    use schema::database::{Hash, Put, Record, Start};
    use schema::declaration::Envelope;
    use schema::kernel::State;
    use schema::test::{CLOUD, LOCKET, alice, declaration, root};
    use schema::{Event as _, Retention, TopicName, native};

    use super::{Database, Open, RETAIN};
    use crate::disk::cut;
    use crate::error::Error;

    /// The topic whose events a copy must hold, each with a file.
    const NOTES: TopicName = TopicName::from_static("test.notes.v1");

    /// A compacted topic, whose deleted events make the store write its file again.
    const FILLER: TopicName = TopicName::from_static("test.filler.v1");

    /// The number of copies taken, each beginning [`APART`] after the one before.
    const COPIES: usize = 8;

    /// The time between the beginnings of two copies, and between a copy's listing of the directory
    /// and its first read.
    const APART: Duration = Duration::from_millis(300);

    /// The wait of a copy after each 4 KiB, which makes the copy of the events take seconds.
    const PAUSE: Duration = Duration::from_millis(4);

    /// The longest the writer writes and a copy reads, so that a fault ends the test.
    const LONGEST: Duration = Duration::from_secs(60);

    /// Appends to the database in `directory` until `copied`, or for [`LONGEST`]: the note of each
    /// number in turn, with a file of it, each recorded in `acknowledged` once the append returns.
    fn write(directory: &Path, acknowledged: &Mutex<Vec<String>>, copied: &AtomicBool) {
        let open = Open::new(directory, 0).expect("opened");
        let retention = |topic: &TopicName| match *topic == FILLER {
            true => Retention::Compact,
            false => Retention::Forever,
        };
        let put = |value: Vec<u8>, file| Put {
            key: None,
            value: Some(value),
            file,
            expected: None,
        };
        let began = Instant::now();
        for number in 0_u32.. {
            if copied.load(Ordering::Relaxed) || began.elapsed() > LONGEST {
                return;
            }
            let note = number.to_string();
            let bytes = Bytes::from(note.clone().into_bytes());
            let staged = open.files.stage(stream::iter([Ok(bytes)]).boxed());
            let staged = block_on(staged).expect("staged");
            let file = open.files.keep(&staged).expect("kept");
            let append = |topic: TopicName, put| {
                let appended = open.store.append(alice(), 0, &topic, vec![put], None);
                appended.expect("appended").expect("no conflict");
            };
            append(NOTES, put(note.clone().into_bytes(), Some(file)));
            acknowledged.lock().push(note);
            append(FILLER, put(vec![0; 300 << 10], None));
            let retained = open.store.retain(&alice(), 0, retention);
            retained.expect("retained");
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Adds to `listed` each file under `directory`, with its size.
    fn list(directory: &Path, listed: &mut Vec<(PathBuf, u64)>) -> io::Result<()> {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            // A staged file may be deleted before it is asked for its size.
            let Ok(metadata) = fs::metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                list(&path, listed)?;
            } else {
                listed.push((path, metadata.len()));
            }
        }
        Ok(())
    }

    /// Copies `from` to `to` as a backup does: it lists the files, then reads each once and slowly,
    /// in an order that `turn` chooses, and leaves out what is deleted meanwhile. On an odd turn it
    /// takes as many bytes of each as it listed, and zeros in place of those that a file lacks.
    /// Returns whether the events were written again while it read them.
    fn copy(from: &Path, to: &Path, turn: usize) -> io::Result<bool> {
        let mut listed = Vec::new();
        list(from, &mut listed)?;
        listed.sort_by_key(|(path, _)| Hash::of(format!("{turn} {}", path.display()).as_bytes()));
        thread::sleep(APART);
        let began = Instant::now();
        let mut replaced = false;
        for (path, size) in listed {
            let Ok(file) = fs::File::open(&path) else {
                continue;
            };
            let to = to.join(path.strip_prefix(from).expect("it is under the directory"));
            fs::create_dir_all(to.parent().expect("it is in a directory"))?;
            let mut copy = fs::File::create(to)?;
            let limit = if turn % 2 == 1 { size } else { u64::MAX };
            let mut read = (&file).take(limit);
            let mut bytes = [0; 4096];
            loop {
                let count = read.read(&mut bytes)?;
                if count == 0 {
                    break;
                }
                assert!(began.elapsed() < LONGEST, "the copy ends");
                copy.write_all(&bytes[..count])?;
                if count == bytes.len() {
                    thread::sleep(PAUSE);
                }
            }
            if copy.metadata()?.len() < size && turn % 2 == 1 {
                copy.set_len(size)?;
            }
            let events = path == from.join("events");
            replaced |= events && fs::metadata(&path)?.ino() != file.metadata()?.ino();
        }
        Ok(replaced)
    }

    /// Returns each note of the database in `directory`, opened, whose file is the note.
    fn notes(directory: &Path) -> Vec<String> {
        let Open { store, files, .. } = Open::new(directory, 0).expect("the copy opens");
        let whole = |record: &Record| {
            let file = record.file.expect("a file");
            let read = files.read(file.hash).expect("the disk is read");
            let chunks: Vec<_> = read
                .map(|file| block_on(file.collect()))
                .unwrap_or_default();
            let chunks = chunks.into_iter();
            let bytes: Vec<u8> = chunks.flat_map(|chunk| chunk.expect("whole")).collect();
            record.value.as_ref() == Some(&bytes)
        };
        let mut notes = Vec::new();
        let mut start = Start::All;
        loop {
            let page = store.page(&NOTES, None, start).expect("a page");
            let whole = page.events.into_iter().filter(whole);
            let values = whole.map(|event| event.value.expect("a value"));
            notes.extend(values.map(|value| String::from_utf8(value).expect("a number")));
            if page.last {
                return notes;
            }
            start = Start::After(page.next);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_database_on_a_full_disk_opens_with_an_expired_event_that_it_cannot_remove() {
        const TOPIC: TopicName = Certificate::TOPIC;
        let directory = tempfile::tempdir().expect("a directory");
        let state = directory.path().join("state");
        let events = state.join(native::DATABASE.as_str());
        fs::create_dir_all(&events).expect("a directory");
        let put = Put {
            key: Some("a".to_owned()),
            value: Some(vec![1]),
            file: None,
            expected: None,
        };
        let open = Open::new(&events, 0).expect("opened");
        let appended = (open.store).append(alice(), 0, &TOPIC, vec![put], None);
        appended.expect("appended").expect("no conflict");
        drop(open);

        // The opening syncs the kernel's directory, the events and its own directory. The removal
        // of the event is the first write.
        cut::fail(3);
        let names = Names {
            locket: LOCKET,
            host: CLOUD,
        };
        let credential = Credential::new(&root(0), names, None);
        let id = EndpointId::from(credential.seed().id());
        let endpoint = net::Network::new(0).endpoint(id, BTreeSet::new());
        let directories = Directories {
            root: directory.path().join("root"),
            state,
        };
        let kernel = Kernel::host(credential, endpoint, directories)
            .native(native::DATABASE, Database::new)
            .start()
            .await
            .expect("the kernel starts");
        let declared = Envelope::seal(&declaration(), &root(0).child(&LOCKET));
        kernel.declare(declared).expect("the declaration applies");
        let database = kernel.native::<Database>(&native::DATABASE);
        let database = database.expect("registered");
        let mut state = database.state();
        let state = state.wait_for(|state| *state != State::Loading).await;
        assert_eq!(*state.expect("the kernel runs"), State::Running);
        let values = || {
            let open = database.shared.open().expect("open");
            let page = open.store.page(&TOPIC, None, Start::All).expect("a page");
            let values = page.events.into_iter().map(|event| event.value);
            values.collect::<Vec<_>>()
        };
        assert_eq!(values(), [Some(vec![1])]);

        cut::succeed();
        tokio::time::sleep(RETAIN).await;
        assert_eq!(values(), [None], "the event is removed once there is room");
    }

    #[test]
    fn a_directory_is_open_once_at_a_time() {
        let directory = tempfile::tempdir().expect("a directory");
        let open = Open::new(directory.path(), 0).expect("opened");
        assert_matches!(Open::new(directory.path(), 0), Err(Error::Lock(_)));
        drop(open);
        assert_matches!(Open::new(directory.path(), 0), Ok(_));
    }

    #[test]
    fn a_copy_taken_while_events_are_written_opens_with_each_acknowledged_before_it_began() {
        let directory = tempfile::tempdir().expect("a directory");
        let (acknowledged, copied) = (Mutex::new(Vec::new()), AtomicBool::new(false));
        let (directory, acknowledged) = (directory.path(), &acknowledged);
        let replaced = thread::scope(|scope| {
            scope.spawn(|| write(directory, acknowledged, &copied));
            let copies = (0..COPIES).map(|turn| {
                thread::sleep(APART);
                scope.spawn(move || {
                    let before = acknowledged.lock().clone();
                    let to = tempfile::tempdir().expect("a directory");
                    let replaced = copy(directory, to.path(), turn).expect("copied");
                    let (notes, count) = (notes(to.path()), before.len());
                    assert!(notes.starts_with(&before), "copy {turn} of {count} notes");
                    replaced && count > 0
                })
            });
            let copies: Vec<_> = copies.collect();
            let ended: Vec<_> = copies
                .into_iter()
                .map(thread::ScopedJoinHandle::join)
                .collect();
            copied.store(true, Ordering::Relaxed);
            ended
        });
        let replaced = replaced
            .into_iter()
            .map(|copy| copy.expect("the copy is whole"));
        let replaced = replaced.filter(|replaced| *replaced).count();
        assert!(
            replaced > 0,
            "the events are written again while a copy reads them"
        );
    }
}
