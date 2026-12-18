//! The database: topics of keyed events, each with an optional body of any size, replicated
//! across the database's hosts. It is the native component `database` of every kernel.
//!
//! An event is `{ topic, key, value, body?, author, offset, time }`: its value is the postcard of
//! one `schema` type, and its body a stream of bytes stored once, named by its BLAKE3 hash. A
//! key's newest event is its value; a removal is an event. Each topic keeps its events forever,
//! for a period, or as the newest of each key ([`Retention`](schema::Retention)). A body lives
//! while a retained event names it, and a day after.
//!
//! # Members
//!
//! The declaration's `databases` are the voters of one Raft group (openraft), and its `replicas`
//! its learners: each member keeps every event in fjall, and the bodies in the locket's bucket or
//! on its own disk. The first voter starts the group once every voter answers, and the leader
//! keeps the group's membership equal to the declaration's. Every other host's instance is a
//! client of the members. Every message between two instances is a request from `database` on
//! one host to `database` on the other, on `locket:database/peer`, which the kernel delivers
//! ([`Kernel::request`], [`Database::handle`]).
//!
//! # Operations
//!
//! A [`Client`] is the database as one principal accesses it, through the operations of
//! [`schema::database::Database`]: `append`, admitted by the leader by the author's grants;
//! `subscribe`, served by a member from a read index, so it holds every acknowledged append; and
//! `read`, of a body named by an event the author may read, verified as it is read. The kernel
//! serves `locket:database` to a component through a client of the component's principal.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use object_store::ObjectStore;
use object_store::client::{HttpError, HttpRequest, HttpResponse};
use parking_lot::Mutex;
use schema::declaration::Declaration;
use schema::kernel::State;
use schema::{Name, Principal, interface};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

pub use net::Message;

mod admit;
mod bodies;
mod bucket;
mod client;
mod error;
mod member;
mod network;
mod peer;
mod raft;
mod serve;
mod store;

pub use client::{Client, Contents, Items};
pub use error::Error;

use member::Member;

/// What the database needs from the kernel that runs it.
pub trait Kernel: Send + Sync + 'static {
    /// Sends `message`, the values of the request `function` of `locket:database/peer`, from this
    /// host's `database` to `database` on `host`, and returns the response.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Retry`] if the host is unreachable, and the request's own error.
    fn request(
        &self,
        host: &Name,
        function: &'static str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>>;

    /// Returns the host's wall time, since the Unix epoch.
    fn now(&self) -> Duration;

    /// Returns a token of this host's `database` for `audience`.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Reject`] if the kernel issues no tokens.
    fn token(&self, audience: &str) -> schema::Result<String>;

    /// Sends `request` to the internet through the kernel's `edge`, and returns the response.
    ///
    /// # Errors
    ///
    /// Returns the failure to send it, or to receive the response.
    fn http(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpResponse, HttpError>>;
}

/// The database of one kernel: a member of the Raft group where the declaration makes the host one,
/// and otherwise a client of the members. Clones share it.
#[derive(Clone)]
pub struct Database {
    shared: Arc<Shared>,
}

impl fmt::Debug for Database {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Database")
            .field("host", &self.shared.host)
            .finish_non_exhaustive()
    }
}

/// The state every part of an instance shares.
pub(crate) struct Shared {
    /// The host the instance runs on, or `None` on the operator's kernel.
    pub(crate) host: Option<Name>,
    pub(crate) kernel: Arc<dyn Kernel>,
    /// The instance's directory, where a member keeps its store and its snapshot.
    pub(crate) directory: PathBuf,
    /// Where a member keeps bodies when the locket has no bucket.
    pub(crate) disk: Arc<dyn ObjectStore>,
    /// The seed of the instance's randomness: its node ids and Raft's timeouts.
    pub(crate) seed: u64,
    /// The declaration the instance applies: the one its kernel admits requests by.
    pub(crate) declaration: watch::Receiver<Option<Arc<Declaration>>>,
    /// The member the instance runs, while the declaration makes its host one.
    pub(crate) member: watch::Sender<Option<Arc<Member>>>,
    /// The instance's state, as its host's status reports it.
    pub(crate) state: watch::Sender<State>,
    /// The member a client forwards to first: the one that answered last.
    pub(crate) preferred: Mutex<Option<Name>>,
    /// The task that starts and stops the member as declarations are applied.
    supervisor: Mutex<Option<AbortOnDropHandle<()>>>,
}

impl Shared {
    /// Returns the declaration the instance applies.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.declaration.borrow().clone()
    }

    /// Returns the member the instance runs, if its host is one.
    pub(crate) fn member(&self) -> Option<Arc<Member>> {
        self.member.borrow().clone()
    }
}

impl Database {
    /// Returns the database of the kernel of `host`, or of the operator's kernel if `host` is
    /// `None`, which keeps its store under `directory` and, when the locket has no bucket, its
    /// bodies in `disk`. It applies each declaration `declarations` receives: its members, its
    /// grants and its topics' retention. Its randomness is derived from `seed`.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub fn new(
        host: Option<Name>,
        directory: PathBuf,
        disk: Arc<dyn ObjectStore>,
        kernel: impl Kernel,
        declarations: watch::Receiver<Option<Arc<Declaration>>>,
        seed: u64,
    ) -> Database {
        let shared = Arc::new(Shared {
            host,
            kernel: Arc::new(kernel),
            directory,
            disk,
            seed,
            declaration: declarations,
            member: watch::Sender::new(None),
            state: watch::Sender::new(State::Running),
            preferred: Mutex::new(None),
            supervisor: Mutex::new(None),
        });
        let supervisor = tokio::spawn(member::supervise(Arc::downgrade(&shared)));
        *shared.supervisor.lock() = Some(AbortOnDropHandle::new(supervisor));
        Database { shared }
    }

    /// Returns the database as `author` accesses it.
    pub fn client(&self, author: Principal) -> Client {
        Client::new(Arc::clone(&self.shared), author)
    }

    /// Handles `message`, the values of the request `function` of `interface`, which `from` sent
    /// and its kernel admitted, and returns the response: a request of `locket:database/peer`
    /// from another instance, or one of `locket:database/database`, the operations of `from`.
    ///
    /// # Errors
    ///
    /// Returns [`schema::Error::Reject`] if `from` may not send the request or it does not decode,
    /// and the request's own error.
    pub async fn handle(
        &self,
        from: &Principal,
        interface: &str,
        function: &str,
        message: Message,
    ) -> schema::Result<Message> {
        match interface {
            interface::database::PEER => serve::handle(&self.shared, from, function, message).await,
            interface::database::DATABASE => {
                let client = self.client(from.clone());
                serve::operation(&client, function, message).await
            }
            interface => Err(schema::Error::Reject(format!(
                "`database` does not handle `{interface}`"
            ))),
        }
    }

    /// Returns a receiver of the instance's state: running as a client, or as a member once its
    /// group has a leader.
    pub fn state(&self) -> watch::Receiver<State> {
        self.shared.state.subscribe()
    }

    /// Stops the instance: its member shuts down and closes its store, and nothing is served
    /// again.
    pub async fn close(&self) {
        drop(self.shared.supervisor.lock().take());
        let member = self.shared.member.send_replace(None);
        if let Some(member) = member {
            member.shutdown().await;
        }
    }
}

/// Runs the blocking function `f` on the calling task's thread and returns its result: in place
/// on a single-threaded runtime, where every task runs in the order the runtime polls it, and
/// otherwise after moving the thread's other tasks to another worker.
pub(crate) fn blocking<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};

    match Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bytes::Bytes;
    use futures::StreamExt as _;
    use futures::future::BoxFuture;
    use object_store::client::{HttpError, HttpRequest, HttpResponse};
    use object_store::memory::InMemory;
    use schema::database::{Database as _, Hash, Put, Start, Topic};
    use schema::kernel::Diagnostic;
    use schema::test::{CLOUD, declaration};
    use schema::{Event as _, Name, Principal, native};

    use super::*;

    /// The kernel of a lone member: it reaches no other host, and its clock is tokio's.
    struct Lone;

    impl Kernel for Lone {
        fn request(
            &self,
            _: &Name,
            _: &'static str,
            _: Message,
        ) -> BoxFuture<'static, schema::Result<Message>> {
            Box::pin(async { Err(schema::Error::Retry("no other host".into())) })
        }

        fn now(&self) -> Duration {
            Duration::from_secs(1_800_000_000) + tokio::time::Instant::now().elapsed()
        }

        fn token(&self, _: &str) -> schema::Result<String> {
            Err(schema::Error::Reject("no tokens".into()))
        }

        fn http(&self, _: HttpRequest) -> BoxFuture<'static, Result<HttpResponse, HttpError>> {
            unreachable!("a lone member's bodies are on its disk")
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_lone_member_begins_appends_and_reads_back() {
        let directory = tempfile::tempdir().expect("a directory");
        let declarations = watch::Sender::new(Some(Arc::new(declaration())));
        let database = Database::new(
            Some(CLOUD),
            directory.path().to_owned(),
            Arc::new(InMemory::new()),
            Lone,
            declarations.subscribe(),
            7,
        );
        let client = database.client(Principal::Operator);
        let kernel = Principal::Component(schema::Placement {
            component: Name::from_static(native::KERNEL),
            host: CLOUD,
        });
        let line = Diagnostic {
            component: Name::from_static(native::KERNEL),
            line: "a line".to_owned(),
            lost: 0,
        };
        let lines = Topic::<Diagnostic, Client>::from(database.client(kernel));
        let appended = tokio::time::timeout(Duration::from_secs(60), lines.publish(&line)).await;
        let offset = appended
            .expect("the member begins within a minute")
            .expect("appended");
        let newest = lines.newest().await.expect("read");
        assert_eq!(
            newest.map(|record| (record.offset, record.value)),
            Some((offset, Some(line)))
        );
        let body = || futures::stream::iter([Ok(Bytes::from_static(b"body"))]).boxed();
        let put = Put::publish(&Diagnostic {
            component: Name::from_static(native::KERNEL),
            line: "with a body".to_owned(),
            lost: 0,
        });
        let appended = client
            .append(vec![put.body(body())])
            .await
            .expect("appended");
        appended.expect("no conflict");
        let read = client.read(&Hash::of(b"body")).await.expect("named");
        let read: Vec<Bytes> = read.map(|chunk| chunk.expect("whole")).collect().await;
        assert_eq!(read.concat(), b"body");
        let mut items = client
            .subscribe(&Diagnostic::TOPIC, None, Start::All)
            .await
            .expect("admitted");
        let mut offsets = Vec::new();
        while let Some(Ok(schema::database::Item::Event(record))) = items.next().await {
            offsets.push(record.offset);
        }
        assert_eq!(offsets.len(), 2);
        database.close().await;
    }
}
