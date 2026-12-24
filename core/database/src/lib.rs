//! The database: topics of events, each of which may have a file of any size. It is the native
//! component `database` ([`kernel::Native`]) of the one host that `components.database.hosts`
//! names, and answers `locket:database/read` and `locket:database/write`. A component on another
//! host reaches it as it reaches any component: its kernel sends the call to the host that runs
//! `database`. It answers each caller for the caller's own topics alone ([`Declaration::owns`]).
//!
//! An event has a position, a key, a value, a file, who wrote it, a time, and the event that caused
//! it. A key's newest event is its value, and a removal is an event. The newest event of a key is
//! always kept, and an older one as long as its topic's [`Retention`](schema::Retention) says.
//!
//! The events (`store`) and their files (`files`) are in the locket's `storage`, a bucket or a
//! folder, which alone keeps them. A process opens the log that is there, and begins one where there
//! is none. Whoever opened it last has it. If anything fails, the process closes the log, waits, and
//! opens it again. Meanwhile the log of the host, the component's state and the `retry` that answers
//! every call say why.
//!
//! An append is acknowledged once its events are in the storage. A caller that gets no answer sends it
//! again with the id that it drew for it. The log knows an id for a week, so the append is stored once.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::future::BoxFuture;
use kernel::{Handle, Message};
use parking_lot::Mutex;
use schema::database::{self, Append, File, Next, Page, Position, ReadFile, Start};
use schema::declaration::{self, Declaration};
use schema::identity::{Id, Locket};
use schema::kernel::State;
use schema::{Caller, Interface, Name, Report, Request, TopicName};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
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
use files::{Contents, Files};
pub use storage::{Identity, Storage, Token, Unaddressed};
use store::Store;

/// How long a read waits for an event before it answers with an empty page.
const WAIT: Duration = Duration::from_secs(60);

/// How often the log and the files are swept of what is no longer kept.
const SWEEP: Duration = Duration::from_secs(60 * 60);

/// How long the storage has to answer. With the time that closing the log takes, a caller is told
/// within a minute why the database does not answer.
const ANSWER: Duration = Duration::from_secs(45);

/// The database of one kernel, open while the declaration places it on the kernel's host. The
/// kernel creates it as it starts ([`kernel::Builder::native`]).
pub struct Database {
    shared: Arc<Shared>,
    /// The task that opens and closes the log.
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
}

/// The log and its files, opened.
#[derive(Debug)]
struct Open {
    store: Store,
    files: Files,
}

impl Open {
    /// Opens the log of `locket` in `storage`, and begins one if there is none.
    async fn new(storage: Storage, locket: Id<Locket>) -> Result<Open, Error> {
        storage.creates_once(locket).await?;
        Ok(Open {
            store: Store::open(&storage, locket).await?,
            files: Files::new(storage, locket)?,
        })
    }

    /// Deletes what the retention of `declaration` no longer keeps at `time`, and the files that no event
    /// names.
    async fn sweep(&self, time: u64, declaration: &Declaration) -> Result<(), Error> {
        self.store.retain(time, &declaration.topics()).await?;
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
        });
        let keeping = tokio::spawn(keep(Arc::clone(&shared)));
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
        Box::pin(async move { shared.close().await })
    }
}

fn random() -> u64 {
    getrandom::u64().expect("the system has randomness")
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
            let append: Append = schema::decode(&message.value)?;
            let topic = self.owned(&by, &append.topic)?;
            let appended = self.append(by, topic, append).await?;
            Ok(Message::from(schema::encode(&appended)))
        } else if is::<database::Store>(&interface, &function) {
            let stored = self.store(message.body).await?;
            Ok(Message::from(schema::encode(&stored)))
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
                body: self.file(&topic, position, start).await?,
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
    fn open(&self) -> Result<Arc<Open>, Error> {
        self.open.borrow().clone().ok_or_else(|| self.closed())
    }

    /// Returns why the log is not open.
    fn closed(&self) -> Error {
        match &*self.state.borrow() {
            State::Restarting(report) => Error::Stopped(report.clone()),
            _ => Error::Closed,
        }
    }

    /// Closes the log.
    async fn close(&self) {
        let open = self.open.send_replace(None);
        if let Some(open) = open {
            open.store.close().await;
        }
    }

    /// Returns the kernel's time, in milliseconds since the Unix epoch.
    fn now(&self) -> u64 {
        let time = (self.kernel.now().duration_since(SystemTime::UNIX_EPOCH)).unwrap_or_default();
        u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
    }

    /// Stores `contents`, for an event to name.
    async fn store(&self, contents: Contents) -> Result<File, Error> {
        let open = self.open()?;
        open.files.store(contents, self.now(), &open.store).await
    }

    /// Appends the puts of `append` to `topic` by `by`.
    async fn append(
        &self,
        by: Caller,
        topic: TopicName,
        append: Append,
    ) -> Result<Position, Error> {
        let Append {
            id, puts, cause, ..
        } = append;
        admit::append(&by, &topic, &puts)?;
        let (open, now) = (self.open()?, self.now());
        // A batch that is begun is written, also where the caller goes away.
        let appended = tokio::spawn(async move {
            let store = &open.store;
            store.append(&by, now, id, &topic, &puts, cause).await
        });
        appended.await.expect("an append does not panic")
    }

    /// Returns the next page of `topic`, or of its key `key` alone, from `start`. After a position,
    /// it waits up to [`WAIT`] for an event, and less where the kernel applies another declaration,
    /// which may not admit the reader.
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
        let waited = sleep(WAIT);
        tokio::pin!(waited);
        loop {
            stored.mark_unchanged();
            let page = opened.store.page(topic, key, start).await?;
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
    async fn file(
        &self,
        topic: &TopicName,
        position: Position,
        start: u64,
    ) -> Result<Contents, Error> {
        let open = self.open()?;
        let contents = match open.store.file(topic, position).await? {
            Some(file) => open.files.read(file, start).await?,
            None => None,
        };
        contents.ok_or_else(|| Error::Fileless {
            topic: topic.clone(),
            position,
        })
    }
}

/// Returns the storage of the database that `declaration` places on `host`, if it does.
fn placed(declaration: Option<&Arc<Declaration>>, host: &Name) -> Option<declaration::Storage> {
    let placed = declaration.filter(|declaration| declaration.database == *host);
    placed.map(|declaration| declaration.storage.clone())
}

/// Returns how long the log stays closed after `error`, the `failures`th in a row: a second, doubling
/// to ten. Another process that opened the log has it for ten minutes, so that two that both believe
/// that it is theirs do not take it from each other all the time.
fn pause(error: &Error, failures: u32) -> Duration {
    match error {
        Error::Taken => Duration::from_secs(10 * 60),
        _ => Duration::from_secs(1_u64 << failures.min(4)).min(Duration::from_secs(10)),
    }
}

/// Has the log of `shared` open while a declaration places the database on its kernel's host. Returns
/// once the kernel is dropped.
async fn keep(shared: Arc<Shared>) {
    let mut declarations = shared.kernel.declarations();
    let host = shared.kernel.host();
    let mut failures = 0;
    loop {
        let storage = placed(declarations.borrow_and_update().as_ref(), host);
        let served = async {
            match &storage {
                Some(_) => shared.serve(&mut failures).await,
                None => std::future::pending().await,
            }
        };
        let failed = tokio::select! {
            biased;
            moved = declarations.wait_for(|it| placed(it.as_ref(), host) != storage) => {
                match moved.map(drop) {
                    Ok(()) => None,
                    Err(_) => return,
                }
            }
            error = served => Some(error),
        };
        let Some((error, storage)) = failed.zip(storage) else {
            shared.state.send_replace(State::Loading);
            shared.close().await;
            continue;
        };
        let why = format!("`{}`: {}", storage.address, Report::new(&error));
        tracing::warn!("the database does not answer: {why}");
        shared.state.send_replace(State::Restarting(why));
        shared.close().await;
        tokio::select! {
            changed = declarations.changed() => if changed.is_err() {
                return;
            },
            () = sleep(pause(&error, failures)) => {}
        }
        failures += 1;
    }
}

impl Shared {
    /// Opens the log in the storage of the declaration, and has it answer the calls until something
    /// fails, which it returns.
    async fn serve(&self, failures: &mut u32) -> Error {
        let declarations = self.kernel.declarations();
        let declaration = || declarations.borrow().clone().expect("one is applied");
        let opened = async {
            let storage = (self.reach)(&declaration())?;
            let opened = Open::new(storage, self.kernel.locket());
            timeout(ANSWER, opened)
                .await
                .map_err(|_| Error::Unanswered)?
        };
        let open = match opened.await {
            Ok(open) => Arc::new(open),
            Err(error) => return error,
        };
        *failures = 0;
        self.open.send_replace(Some(Arc::clone(&open)));
        self.state.send_replace(State::Running);
        let swept = async {
            loop {
                if let Err(error) = open.sweep(self.now(), &declaration()).await {
                    return error;
                }
                sleep(SWEEP).await;
            }
        };
        tokio::select! {
            biased;
            error = swept => error,
            closed = open.store.closed() => closed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pause_doubles_to_ten_seconds_and_is_ten_minutes_after_another_process_opened_the_log() {
        let pauses = [0, 1, 2, 3, 4, 100].map(|failures| pause(&Error::Unanswered, failures));
        assert_eq!(pauses.map(|pause| pause.as_secs()), [1, 2, 4, 8, 10, 10]);
        assert_eq!(pause(&Error::Taken, 0).as_secs(), 600);
    }
}
