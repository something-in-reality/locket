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
//! The events ([`store`]) and their files ([`files`]) are in the locket's [`storage`], a bucket or a
//! folder, which alone keeps them: the database answers while the storage does. In its directory on
//! the host is a [`copy`](store::Store::copy) of the events, written every hour, which the host's
//! backup takes. Renamed to `restore`, it replaces the log at the next opening. That is how a log is
//! restored, how one comes to another storage, and how one of an old version of SlateDB is read. A
//! log that ends before the copy does is an old one, and is not opened.
//!
//! Where a declaration names another storage, the log goes on in the one before until all of it and
//! its files are in the other.
//!
//! An append is acknowledged once its events and files are in the storage. Where the log closes
//! before the storage answers, it is opened again and asked whether the events are there, so an
//! append is stored once or refused. A caller whose connection ends before the answer cannot know,
//! and appends again on the same condition ([`Expected`](schema::database::Expected)): the events
//! are then there once, and the conflict names the first of them.
//!
//! The database opens its log again whenever that closes: at once, and after longer and longer waits
//! where that fails. Meanwhile the log of the host, the component's state and the `retry` that
//! answers every call say why.

use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};
use std::{fmt, fs};

use atomic_write_file::AtomicWriteFile;
use backon::BackoffBuilder as _;
use futures::future::BoxFuture;
use kernel::{Handle, Message, blocking};
use parking_lot::Mutex;
use schema::database::{Append, Hash, Next, Page, Position, Put, ReadFile, Start};
use schema::declaration::Declaration;
use schema::kernel::{Ended, State};
use schema::outage::Outage;
use schema::{Caller, Event as _, Interface, Placement, Report, Request, TopicName, native};
use slatedb::CloseReason;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;

mod admit;
mod error;
#[cfg(any(test, feature = "test-utils"))]
pub mod faults;
mod files;
#[cfg(test)]
mod guarantees;
mod storage;
mod store;

use error::Error;
use files::{Contents, Files, Staged};
pub use storage::{Identity, Storage, Token, Unaddressed};
use store::{Appended, Head, Owner, Store};

/// How long a read waits for an event before it answers with an empty page.
const WAIT: Duration = Duration::from_secs(60);

/// How often the topics' retention is applied, which is a write each time it deletes something.
const RETAIN: Duration = Duration::from_secs(10 * 60);

/// How often the files that no event names are looked for, and the log is copied.
const HOURLY: Duration = Duration::from_secs(60 * 60);

/// How often a log is copied that is larger than what is kept of it in memory ([`store::HELD`]).
const DAILY: Duration = Duration::from_secs(24 * 60 * 60);

/// How long the storage may answer nothing before an attempt to open the log counts as failed, and
/// how long an attempt may take before it is said that it goes on.
const OPENING: Duration = Duration::from_secs(60);

/// How long the storage may take before it is asked what is the matter: with the answer, less than the
/// ten seconds after which a command says that the database does not answer.
const SLOW: Duration = Duration::from_secs(5);

/// Returns the last position in the copy at `path`, or `None` if it is no copy.
#[cfg(feature = "test-utils")]
pub fn copied(path: &Path) -> Option<u64> {
    store::copied(path).ok().filter(|last| *last > 0)
}

/// The waits between attempts to open the log: 1 s, doubling to a minute, without end.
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

/// How the database reaches the storage of a declaration.
type Reach = Box<dyn Fn(&Declaration) -> Result<Storage, Unaddressed> + Send + Sync>;

/// What the task and the calls share.
struct Shared {
    kernel: Handle,
    reach: Reach,
    /// The log and the files, while they are open.
    open: watch::Sender<Option<Arc<Open>>>,
    state: watch::Sender<State>,
    /// Locked by whoever writes to the log.
    writing: tokio::sync::Mutex<()>,
    /// Since when and why no event is taken, while that is so.
    stopped: watch::Sender<Option<Stopped>>,
    /// What is to be told in the log of the times when it was so.
    outages: Mutex<Vec<Outage>>,
    /// Told once there is another.
    resumed: Notify,
    /// The number that tells this process from another of the same host.
    process: u64,
    /// Who this process was when it last had the log.
    owner: Mutex<Option<Owner>>,
    /// The storage in which this process last had it, and where it is until it is carried over.
    place: Mutex<Option<Storage>>,
}

#[derive(Debug, Clone)]
struct Stopped {
    /// In milliseconds since the Unix epoch.
    since: u64,
    why: String,
}

/// The log and its files, opened.
#[derive(Debug)]
struct Open {
    store: Store,
    files: Files,
    storage: Storage,
    /// The last position of the log when it was last copied, and from when it is copied again.
    copied: Mutex<Option<(Position, Instant)>>,
}

impl Open {
    /// Opens the log of `storage` at `time` as `owner`, which last had it as `before`. The host's
    /// `directory` has the `copy` of the log; if it has a `restore`, the log is made anew from that,
    /// which then is the copy.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Head::admit`], [`Error::Lost`] if the log ends before the copy,
    /// [`Error::Unreadable`], and the errors of the storage, the copy and the disk.
    async fn new(
        storage: Storage,
        owner: &Owner,
        before: Option<&Owner>,
        directory: &Path,
        time: u64,
    ) -> Result<Open, Error> {
        let (copy, restore) = (directory.join("copy"), directory.join("restore"));
        let held = Head::read(&storage).await?;
        if let Some(held) = &held {
            held.admit(owner, before)?;
        }
        let mut head = Head {
            owner: owner.clone(),
            log: held.as_ref().map_or(0, |held| held.log),
        };
        let is_restored = fs::exists(&restore)?;
        let mut least = 0;
        if is_restored {
            head.renew(&storage, &fs::read(&restore)?).await?;
        } else {
            least = store::copied(&copy)?;
            if held.as_ref() != Some(&head) {
                head.write(&storage).await?;
            }
        }
        store::clean(&storage, head.log).await?;
        let opened = async |log| {
            let store = Store::open(&storage, log).await?;
            if *store.stored().borrow() < Position::from(least) {
                store.close().await;
                return Err(Error::Lost {
                    directory: directory.to_owned(),
                });
            }
            store.begin(time).await?;
            Ok(store)
        };
        let mut store = opened(head.log).await;
        // SlateDB writes to no log whose last write is of a time that this host's clock has not
        // reached, but that is all it keeps from the log.
        if let Err(Error::Log(error)) = &store
            && error.kind() == slatedb::ErrorKind::Invalid
        {
            tracing::warn!("the log is ahead of this host's clock, and is written anew: {error}");
            head.renew(&storage, &store::read(&storage, head.log).await?)
                .await?;
            store = opened(head.log).await;
        }
        let store = store.map_err(|error| match error {
            Error::Log(source) if source.kind() == slatedb::ErrorKind::Data => Error::Unreadable {
                directory: directory.to_owned(),
                source,
            },
            error => error,
        })?;
        let open = Open {
            store,
            files: Files::new(storage.clone(), time)?,
            storage,
            copied: Mutex::new(None),
        };
        if is_restored {
            // This ends after every log that went on without what was restored.
            open.copy(&copy).await?;
            fs::remove_file(&restore)?;
        }
        Ok(open)
    }

    /// Writes a copy of the log to `to`, and returns its size.
    async fn copy(&self, to: &Path) -> Result<u64, Error> {
        let mut file = AtomicWriteFile::open(to)?;
        let size = self.store.copy(&mut file).await?;
        blocking(|| file.commit())?;
        Ok(size)
    }

    /// Writes a copy of the log to `directory` if one is due and there are events since the last, and deletes the
    /// files that no event names.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Store::copy`] and [`Files::sweep`], and the disk's.
    async fn hourly(&self, time: u64, directory: &Path) -> Result<(), Error> {
        let last = *self.store.stored().borrow();
        let copied = *self.copied.lock();
        if copied.is_none_or(|(copied, until)| copied != last && until <= Instant::now()) {
            let size = self.copy(&directory.join("copy")).await?;
            let fits = size <= store::HELD;
            let until = Instant::now() + if fits { Duration::ZERO } else { DAILY };
            *self.copied.lock() = Some((last, until));
        }
        self.files.sweep(time, &self.store).await
    }
}

impl Database {
    /// Returns the database of the kernel that `kernel` reaches, in the storage that its
    /// declaration names.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub fn new(kernel: Handle) -> Database {
        let host = kernel.clone();
        Database::reaching(kernel, move |declaration| {
            let identity = declaration.audience(host.host()).map(|audience| {
                let (kernel, for_audience) = (host.clone(), audience.clone());
                let token = Arc::new(move || kernel.token(&for_audience));
                Identity { audience, token }
            });
            Storage::open(&declaration.storage.address, identity)
        })
    }

    /// Returns the database of the kernel that `kernel` reaches, in the storage that `reach` gives
    /// for a declaration.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub fn reaching(
        kernel: Handle,
        reach: impl Fn(&Declaration) -> Result<Storage, Unaddressed> + Send + Sync + 'static,
    ) -> Database {
        let shared = Arc::new(Shared {
            kernel,
            reach: Box::new(reach),
            open: watch::Sender::new(None),
            state: watch::Sender::new(State::Loading),
            writing: tokio::sync::Mutex::default(),
            stopped: watch::Sender::new(None),
            outages: Mutex::default(),
            resumed: Notify::new(),
            process: getrandom::u64().expect("the system has randomness"),
            owner: Mutex::default(),
            place: Mutex::default(),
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
        let shared = Arc::clone(&self.shared);
        Box::pin(async move {
            shared.close().await;
            shared.stopped.send_replace(None);
        })
    }
}

/// Returns whether a call of `function` of `interface` is an `R`.
fn is<R: Request>(interface: &Interface, function: &str) -> bool {
    R::INTERFACE.serves(interface) && R::FUNCTION == function
}

impl Shared {
    /// Answers `message`, the call by `by` of `function` of `interface`, which the kernel admitted.
    async fn answer(
        self: Arc<Self>,
        by: Caller,
        interface: Interface,
        function: String,
        message: Message,
    ) -> schema::Result<Message> {
        if is::<Append>(&interface, &function) {
            let Append { topic, puts, cause } = schema::decode(&message.value)?;
            let puts = filed(puts, message.streams)?;
            let topic = self.owned(&by, &topic)?;
            let appended = self.append(by, &topic, puts, cause).await?;
            Ok(Message::from(schema::encode(&appended)))
        } else if is::<Next>(&interface, &function) {
            let Next { topic, key, start } = schema::decode(&message.value)?;
            let topic = self.owned(&by, &topic)?;
            let page = self.next(&topic, key.as_deref(), start).await?;
            Ok(Message::from(schema::encode(&page)))
        } else if is::<ReadFile>(&interface, &function) {
            let ReadFile {
                topic,
                position,
                start,
            } = schema::decode(&message.value)?;
            let topic = self.owned(&by, &topic)?;
            Ok(Message {
                value: schema::encode(&()),
                streams: vec![self.file(&topic, position, start).await?],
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

    /// Returns the log and its files, if they are open.
    ///
    /// # Errors
    ///
    /// Returns the error of [`Shared::closed`] if they are not.
    fn open(&self) -> Result<Arc<Open>, Error> {
        self.open.borrow().clone().ok_or_else(|| self.closed())
    }

    /// Returns why the log is not open: [`Error::Stopped`] if it did not open or closed, and
    /// [`Error::Closed`] otherwise.
    fn closed(&self) -> Error {
        match &*self.state.borrow() {
            State::Restarting(Ended::State(report)) => Error::Stopped(report.clone()),
            _ => Error::Closed,
        }
    }

    /// Has the state, the host's log and each caller say `why` no event is taken, which is so since
    /// `since`.
    fn stop(&self, since: u64, why: String) {
        self.stopped.send_if_modified(|stopped| {
            let first = stopped.is_none();
            stopped.get_or_insert_with(|| Stopped {
                since,
                why: why.clone(),
            });
            first
        });
        let state = State::Restarting(Ended::State(why.clone()));
        let told = |before: &mut State| std::mem::replace(before, state.clone()) != state;
        if self.state.send_if_modified(told) {
            tracing::warn!("no event is taken until this is over: {why}");
        }
    }

    /// Ends what [`Shared::stop`] began, once the log is open, which the log of the locket tells too.
    fn resume(&self) {
        if self.open.borrow().is_none() {
            return;
        }
        let Some(Stopped { since, why }) = self.stopped.send_replace(None) else {
            return;
        };
        self.state.send_replace(State::Running);
        tracing::info!("events are taken again; they were not because of this: {why}");
        let until = self.now();
        self.outages.lock().push(Outage { since, until, why });
        self.resumed.notify_one();
    }

    /// Returns why no event is taken, once it is so, or once `storage` takes none though it is asked
    /// after [`SLOW`]. Whoever waits for it gives up what waits for the storage, so that a caller
    /// is told, and what it brought is not held in memory for as long as the storage is away.
    async fn stopped(&self, storage: &Storage) -> Error {
        let mut stopped = self.stopped.subscribe();
        tokio::select! {
            biased;
            Ok(stopped) = stopped.wait_for(Option::is_some) => {
                Error::Stopped(stopped.as_ref().expect("it is so").why.clone())
            }
            error = silent(storage, Duration::ZERO) => {
                Error::Stopped(report(storage.address(), &error))
            }
        }
    }

    /// Closes the log.
    async fn close(&self) {
        let open = self.open.send_replace(None);
        if let Some(open) = open {
            open.store.close().await;
        }
    }

    /// Awaits `write` to `open` for the holder of `writing`, and says that no event is taken while the
    /// storage takes none.
    ///
    /// # Errors
    ///
    /// Returns the error of `write`, and [`Error::Closed`] once `open` is closed.
    async fn write<T>(
        &self,
        open: &Open,
        write: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        let storage = &open.storage;
        let since = self.now();
        let told = async {
            let error = silent(storage, Duration::ZERO).await;
            self.stop(since, report(storage.address(), &error));
            std::future::pending().await
        };
        let written = tokio::select! {
            biased;
            written = write => written,
            () = open.store.ended() => Err(Error::Closed),
            never = told => never,
        };
        if written.is_ok() {
            self.resume();
        }
        written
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
    /// Returns the errors of [`Shared::open`], [`admit::append`], [`Files::stage`] and
    /// [`Shared::stored`].
    async fn append(
        self: Arc<Self>,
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
                Some(contents) => Some(tokio::select! {
                    biased;
                    staged = open.files.stage(contents) => staged?,
                    stopped = self.stopped(&open.storage) => return Err(stopped),
                }),
                None => None,
            };
            staged.push((put, file));
        }
        let topic = topic.clone();
        // A caller that goes away leaves no batch half accounted for.
        let stored = tokio::spawn(async move { self.stored(open, by, topic, staged, cause).await });
        stored.await.expect("an append does not panic")
    }

    /// Appends `staged` to `topic` by `by` in `open`. Where the log closes before the storage
    /// answers, the log that is opened next says whether the events are there.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Files::keep`] and [`Store::append`]; after [`Error::Unknown`], the
    /// events may be there.
    async fn stored(
        &self,
        mut open: Arc<Open>,
        by: Caller,
        topic: TopicName,
        staged: Vec<(Put<()>, Option<Staged>)>,
        cause: Option<Position>,
    ) -> Result<Appended, Error> {
        let mut puts = Vec::with_capacity(staged.len());
        for (put, staged) in staged {
            let file = match staged {
                Some(staged) => Some(open.files.keep(staged).await?),
                None => None,
            };
            puts.push(Put {
                key: put.key,
                value: put.value,
                file,
                expected: put.expected,
            });
        }
        let mut unknown = None;
        loop {
            let turn = tokio::select! {
                biased;
                turn = self.writing.lock() => turn,
                stopped = self.stopped(&open.storage), if unknown.is_none() => return Err(stopped),
            };
            let append = async {
                if let Some(first) = unknown
                    && open.store.has(first).await?
                {
                    return Ok(Ok(first));
                }
                let now = self.now();
                open.store.append(&by, now, &topic, &puts, cause).await
            };
            match self.write(&open, append).await {
                Err(Error::Unknown { first, source }) => {
                    tracing::debug!("an append is unanswered: {}", Report::new(&*source));
                    unknown = Some(first);
                }
                // The log closed before a write of this append, or before it said whether the events
                // are there.
                Err(Error::Log(_) | Error::Closed) => {}
                answered => return answered,
            }
            drop(turn);
            open = match self.reopened(&open).await {
                Some(open) => open,
                None => {
                    let source = Box::new(self.closed());
                    return Err(match unknown {
                        Some(first) => Error::Unknown { first, source },
                        None => *source,
                    });
                }
            };
        }
    }

    /// Returns `closed` opened again, once it is, or `None` if it is not to be opened here.
    async fn reopened(&self, closed: &Arc<Open>) -> Option<Arc<Open>> {
        let (mut open, mut stopped) = (self.open.subscribe(), self.stopped.subscribe());
        loop {
            match &*open.borrow_and_update() {
                Some(open) if !Arc::ptr_eq(open, closed) => {
                    let is_same = open.storage.address() == closed.storage.address();
                    return is_same.then(|| Arc::clone(open));
                }
                None if stopped.borrow_and_update().is_none() => return None,
                _ => {}
            }
            tokio::select! {
                Ok(()) = open.changed() => {}
                Ok(()) = stopped.changed() => {}
            }
        }
    }

    /// Returns the next page of `topic`, or of its key `key` alone, from `start`. After a position,
    /// it waits up to [`WAIT`] for an event, and less where the kernel applies another declaration,
    /// which may not admit the reader.
    ///
    /// # Errors
    ///
    /// Returns the error of [`Shared::closed`] if the log is closed, [`Error::Closed`] once it
    /// closes, and the errors of [`Store::page`].
    async fn next(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        mut start: Start,
    ) -> Result<Page, Error> {
        let mut open = self.open.subscribe();
        let mut declarations = self.kernel.declarations();
        declarations.mark_unchanged();
        let opened = open.borrow_and_update().clone();
        let opened = opened.ok_or_else(|| self.closed())?;
        let mut stored = opened.store.stored();
        let waited = tokio::time::sleep(WAIT);
        tokio::pin!(waited);
        loop {
            stored.mark_unchanged();
            let page = tokio::select! {
                biased;
                page = opened.store.page(topic, key, start) => page?,
                stopped = self.stopped(&opened.storage) => return Err(stopped),
            };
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

    /// Returns the bytes of the file of the event of `topic` at `position`, from the `start`th on.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Shared::open`], [`Error::Fileless`], and the storage's error.
    async fn file(
        &self,
        topic: &TopicName,
        position: Position,
        start: u64,
    ) -> Result<Contents, Error> {
        let open = self.open()?;
        let contents = async {
            match open.store.file(topic, position).await? {
                Some(file) => open.files.read(file, start).await,
                None => Ok(None),
            }
        };
        let contents = tokio::select! {
            biased;
            contents = contents => contents?,
            stopped = self.stopped(&open.storage) => return Err(stopped),
        };
        contents.ok_or_else(|| Error::Fileless {
            topic: topic.clone(),
            position,
        })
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

/// Returns why `storage` takes no object, once it has taken none for `long`. It is asked each
/// [`SLOW`].
async fn silent(storage: &Storage, long: Duration) -> Error {
    let mut since = None;
    loop {
        tokio::time::sleep(SLOW).await;
        match storage.refusal().await {
            None => since = None,
            Some(error) if since.get_or_insert_with(Instant::now).elapsed() >= long => {
                return error;
            }
            Some(_) => {}
        }
    }
}

/// Returns `error` and its sources on one line, after the address of the storage.
fn report(address: &str, error: &Error) -> String {
    format!("`{address}`: {}", Report::new(error))
}

/// Opens the database `shared` while a declaration places it on its kernel's host, opens it again
/// whenever its log closes, and applies the topics' retention as it opens and each [`RETAIN`] after.
/// Returns once the kernel is dropped.
async fn keep(shared: Weak<Shared>) {
    let Some(mut declarations) = shared.upgrade().map(|shared| shared.kernel.declarations()) else {
        return;
    };
    let mut waits = WAITS.build();
    let mut hourly = Instant::now();
    loop {
        let declaration = declarations.borrow_and_update().clone();
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let host = shared.kernel.host();
        let placed = declaration.filter(|declaration| declaration.database == *host);
        let was_open = shared.open.borrow().is_some();
        let mut wait = RETAIN;
        if let Some(declaration) = placed {
            let kept = shared.kept(&declaration).await;
            if kept.is_ok() && was_open {
                waits = WAITS.build();
            }
            if let Err(error) = kept {
                let why = report(&declaration.storage.address, &error);
                let is_taking = shared.stopped.borrow().is_none();
                match error {
                    Error::Unmoved { .. } if is_taking => tracing::warn!("{why}"),
                    _ => shared.stop(shared.now(), why),
                }
                if matches!(error, Error::Owned { .. }) {
                    // The database goes on elsewhere.
                    shared.stopped.send_replace(None);
                }
                wait = waits.next().expect("the waits are without end");
            }
            if hourly <= Instant::now() && shared.stopped.borrow().is_none() {
                hourly = Instant::now() + HOURLY;
                shared.hourly().await;
            }
        } else if was_open {
            shared.close().await;
            *shared.place.lock() = None;
            shared.stopped.send_replace(None);
            shared.state.send_replace(State::Loading);
        }
        let open = shared.open.borrow().clone();
        let closed = async {
            match &open {
                Some(open) => (open.store.closed().await, open.storage.address()),
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            changed = declarations.changed() => if changed.is_err() {
                return;
            },
            () = tokio::time::sleep(wait) => {}
            () = shared.resumed.notified() => {}
            (reason, storage) = closed => {
                let why = match reason {
                    CloseReason::Fenced => {
                        "another process opened the log, or it is unknown whether a write arrived"
                    }
                    _ => "the log closed after a failure",
                };
                shared.stop(shared.now(), format!("`{storage}`: {why}; it is opened again"));
                shared.close().await;
                let pause = waits.next().expect("the waits are without end");
                tokio::time::sleep(pause).await;
            }
        }
    }
}

impl Shared {
    /// Carries the log over to the storage that `declaration` says if it is in another, opens it if it
    /// is closed, and applies the retention of the declaration's topics to it. No call reads it before
    /// the retention is applied or fails. Then it appends the outages that are to be told.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unmoved`], after which the log is where it was, the errors of
    /// [`Shared::opened`], after which it is closed, and those of [`Store::retain`] and
    /// [`Store::append`], after which it is open.
    async fn kept(&self, declaration: &Declaration) -> Result<(), Error> {
        let mut opened = self.open.borrow().clone();
        let is_replaced = fs::exists(self.kernel.directory().join("restore"))?;
        // A log that is elsewhere and closed is opened there again first.
        if let Some(from) = self.elsewhere(declaration)
            && (is_replaced || opened.is_some())
        {
            let moved = self.moved(opened.take().filter(|_| !is_replaced), declaration);
            moved.await.map_err(|source| Error::Unmoved {
                from: from.address().to_owned(),
                directory: self.kernel.directory().to_owned(),
                source: Box::new(source),
            })?;
        }
        let open = match &opened {
            Some(open) => Arc::clone(open),
            None => Arc::new(self.opened(declaration).await?),
        };
        let by = Caller::Component(Placement {
            component: native::DATABASE,
            host: self.kernel.host().clone(),
        });
        let topics = declaration.topics();
        let retained = {
            let _turn = self.writing.lock().await;
            let retain = open.store.retain(&by, self.now(), &topics);
            self.write(&open, retain).await
        };
        if opened.is_none() {
            self.open.send_replace(Some(Arc::clone(&open)));
            self.state.send_replace(State::Running);
            self.resume();
        }
        retained?;
        let outages = std::mem::take(&mut *self.outages.lock());
        for outage in outages {
            let _turn = self.writing.lock().await;
            let put = Put {
                key: None,
                value: Some(schema::encode(&outage)),
                file: None,
                expected: None,
            };
            let (topic, puts) = (Outage::TOPIC, [put]);
            let append = open.store.append(&by, self.now(), &topic, &puts, None);
            if let Err(error) = self.write(&open, append).await {
                self.outages.lock().push(outage);
                return Err(error);
            }
        }
        Ok(())
    }

    /// Returns the storage that has the log, if it is another than that of `declaration`.
    fn elsewhere(&self, declaration: &Declaration) -> Option<Storage> {
        let place = self.place.lock().clone();
        place.filter(|place| place.address() != declaration.storage.address)
    }

    /// Carries the log and the files of `open` over to the storage of `declaration`, the log as
    /// `restore`, from which it is made there, and closes it. `None` is for a `restore` that is there
    /// already, and is the log.
    ///
    /// # Errors
    ///
    /// Returns the errors of both storages and of the disk, after which the log is where it was.
    async fn moved(&self, open: Option<Arc<Open>>, declaration: &Declaration) -> Result<(), Error> {
        // Held until the log is closed, so that no event comes after its copy.
        let mut turn = None;
        if let Some(open) = open {
            let to = (self.reach)(declaration)?;
            if let Some(error) = to.refusal().await {
                return Err(error);
            }
            let restore = self.kernel.directory().join("restore");
            let carried = async {
                open.files.carry(&to).await?;
                let turn = self.writing.lock().await;
                // Those that came meanwhile.
                open.files.carry(&to).await?;
                open.copy(&restore).await?;
                Ok::<_, Error>(turn)
            };
            turn = Some(tokio::select! {
                biased;
                carried = carried => carried?,
                stopped = self.stopped(&open.storage) => return Err(stopped),
                error = silent(&to, OPENING) => return Err(error),
            });
        }
        self.close().await;
        *self.place.lock() = None;
        drop(turn);
        Ok(())
    }

    /// Does what is done each hour, and has the host's log say what of it failed: the next hour does
    /// it again.
    async fn hourly(&self) {
        let Ok(open) = self.open() else {
            return;
        };
        let hourly = async {
            tokio::select! {
                biased;
                done = open.hourly(self.now(), self.kernel.directory()) => done,
                stopped = self.stopped(&open.storage) => Err(stopped),
            }
        };
        if let Err(error) = hourly.await {
            let why = report(open.storage.address(), &error);
            tracing::warn!("the log is not copied, or files that no event names are kept: {why}");
        }
    }

    /// Opens the log where it is, or else in the storage of `declaration`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Open::new`], and the storage's once it has taken nothing for [`OPENING`].
    async fn opened(&self, declaration: &Declaration) -> Result<Open, Error> {
        let directory = self.kernel.directory();
        fs::create_dir_all(directory)?;
        let owner = Owner {
            locket: self.kernel.locket(),
            declaration: (declaration.serial, Hash::of(&schema::encode(declaration))),
            host: self.kernel.host().clone(),
            process: self.process,
        };
        let elsewhere = self.elsewhere(declaration);
        let storage = elsewhere.map_or_else(|| (self.reach)(declaration), Ok)?;
        let (before, time) = (self.owner.lock().clone(), self.now());
        let opening = Open::new(storage.clone(), &owner, before.as_ref(), directory, time);
        let told = async {
            tokio::time::sleep(OPENING).await;
            self.stop(time, format!("`{storage}`: the log is still being opened"));
            std::future::pending().await
        };
        let open = tokio::select! {
            biased;
            open = opening => open?,
            error = silent(&storage, OPENING) => return Err(error),
            never = told => never,
        };
        *self.owner.lock() = Some(owner);
        *self.place.lock() = Some(storage);
        Ok(open)
    }
}
