//! The database: topics of keyed events, each with an optional body of any size, replicated
//! across the database's hosts. It is the native component `database` of every kernel, which
//! registers it ([`kernel::Native`]).
//!
//! An event is `{ topic, key, value, body?, author, offset, time }`: its value is the postcard of
//! one `schema` type, and its body a stream of bytes stored once, named by its BLAKE3 hash. A
//! key's newest event is its value; a removal is an event. Each topic keeps its events forever,
//! for a period, or as the newest of each key ([`Retention`](schema::Retention)). A body lives
//! while a retained event names it, and a day after.
//!
//! # The primary and its followers
//!
//! The declaration's `database` host is the primary, and its `replicas` are followers. The primary
//! appends every event to its store, in fjall, and serves every operation; bodies are kept in the
//! locket's bucket or on its own disk. Each follower follows the primary from the offset of its
//! last event, stores the events at their offsets, and fetches each body it lacks by its hash. An
//! empty primary begins only once no follower holds an event, and a follower becomes the primary
//! when a declaration names it. Every other host's instance, and the operator's, forwards each operation
//! to the primary. Every message between two instances is a request from `database` on one host
//! to `database` on the other, on `locket:database/peer`, which the kernel delivers
//! ([`Handle::send`], [`kernel::Native::handle`]). The instance applies the declaration its kernel
//! admits requests by ([`Handle::declarations`]).
//!
//! # Operations
//!
//! A [`Client`] is the database as one principal accesses it, through the operations of
//! [`schema::database::Database`]: `append`, admitted by the primary by the author's grants;
//! `subscribe`, served by the primary, so it holds every acknowledged append; and `read`, of a
//! body named by an event the author may read, verified as it is read. The database serves
//! `locket:database` to a component through a client of the component's principal: linked into
//! the component's instance, or as the messages of a request whose sender is the author.
//!
//! # Examples
//!
//! Registering the database of a host's kernel:
//!
//! ```no_run
//! use std::sync::Arc;
//!
//! use database::Database;
//! use identity::{Credential, Host};
//! use kernel::{Directories, Kernel};
//! use schema::native;
//!
//! # async fn run(
//! #     credential: Credential<Host>,
//! #     endpoint: net::Endpoint,
//! #     directories: Directories,
//! # ) -> Result<(), Box<dyn std::error::Error>> {
//! let directory = directories.state.join(native::DATABASE.as_str());
//! let bodies = object_store::memory::InMemory::new();
//! let host = credential.names().host.clone();
//! let database = Database::new(Some(host), directory, Arc::new(bodies));
//! let kernel = Kernel::host(credential, endpoint, directories)
//!     .native(native::DATABASE, database.clone())
//!     .start()
//!     .await?;
//! # Ok(())
//! # }
//! ```

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use kernel::{Handle, blocking};
use object_store::ObjectStore;
use parking_lot::Mutex;
use schema::declaration::Declaration;
use schema::kernel::State;
use schema::{Name, Principal};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;

mod admit;
mod bodies;
mod bucket;
mod client;
mod error;
mod follower;
mod member;
mod native;
mod peer;
mod primary;
mod serve;
mod store;

pub use admit::Invalid;
pub use client::{Client, Contents, Items};
pub use error::{Error, Failed, Unreadable};

use member::Member;

/// A member's log as its store holds it, for a simulation to check the database's rules.
#[cfg(feature = "test-utils")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Log {
    /// Whether the member is a follower, or the primary.
    pub follower: bool,
    /// The instance's state, as its host's status reports it.
    pub state: State,
    /// The offset of the last event.
    pub offset: schema::database::Offset,
    /// Each epoch at its first offset: the serial of the declaration under which a member began
    /// as the primary.
    pub epochs: Vec<(schema::database::Offset, u64)>,
    /// Each event the store holds, in order.
    pub events: Vec<schema::database::Record>,
}

/// The database of one kernel: the primary or a follower where the declaration makes the host one,
/// and otherwise a client of the primary. Clones share it.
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
    /// The instance's directory, where a member keeps its store.
    pub(crate) directory: PathBuf,
    /// Where a member keeps bodies when the locket has no bucket.
    pub(crate) disk: Arc<dyn ObjectStore>,
    /// The kernel, once it starts the instance.
    started: OnceLock<Started>,
    /// The member the instance runs, while the declaration makes its host one.
    pub(crate) member: watch::Sender<Option<Arc<Member>>>,
    /// The instance's state, as its host's status reports it.
    pub(crate) state: watch::Sender<State>,
    /// The task that starts and stops the member as declarations are applied.
    supervisor: Mutex<Option<AbortOnDropHandle<()>>>,
}

/// The kernel that started an instance, and the declarations it applies.
struct Started {
    kernel: Handle,
    declarations: watch::Receiver<Option<Arc<Declaration>>>,
}

impl Shared {
    /// Returns the kernel that started the instance.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unavailable`] before the kernel starts it.
    pub(crate) fn kernel(&self) -> Result<&Handle, Error> {
        let started = self.started.get();
        started
            .map(|started| &started.kernel)
            .ok_or_else(|| Error::unavailable(error::Unanswered::Unstarted))
    }

    /// Returns the declaration the instance applies: the one its kernel admits requests by.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.started.get()?.declarations.borrow().clone()
    }

    /// Returns a receiver of each declaration the instance applies.
    pub(crate) fn declarations(&self) -> watch::Receiver<Option<Arc<Declaration>>> {
        match self.started.get() {
            Some(started) => started.declarations.clone(),
            None => watch::Sender::new(None).subscribe(),
        }
    }

    /// Returns the member the instance runs, if its host is one.
    pub(crate) fn member(&self) -> Option<Arc<Member>> {
        self.member.borrow().clone()
    }
}

impl Database {
    /// Returns the database of the kernel of `host`, or of the operator's kernel if `host` is
    /// `None`, which keeps its store under `directory` and, when the locket has no bucket, its
    /// bodies in `disk`. It serves nothing until a kernel starts it.
    pub fn new(host: Option<Name>, directory: PathBuf, disk: Arc<dyn ObjectStore>) -> Database {
        let shared = Arc::new(Shared {
            host,
            directory,
            disk,
            started: OnceLock::new(),
            member: watch::Sender::new(None),
            state: watch::Sender::new(State::Running),
            supervisor: Mutex::new(None),
        });
        Database { shared }
    }

    /// Starts the instance on the kernel `kernel`: it applies each declaration the kernel
    /// applies, and runs the primary or a follower while one makes its host one. Starting it
    /// again has no effect.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub(crate) fn start(&self, kernel: Handle) {
        let declarations = kernel.declarations();
        if self
            .shared
            .started
            .set(Started {
                kernel,
                declarations,
            })
            .is_err()
        {
            return;
        }
        let supervisor = tokio::spawn(member::supervise(Arc::downgrade(&self.shared)));
        *self.shared.supervisor.lock() = Some(AbortOnDropHandle::new(supervisor));
    }

    /// Returns the database as `author` accesses it.
    pub fn client(&self, author: Principal) -> Client {
        Client::new(Arc::clone(&self.shared), author)
    }

    /// Returns the log of the instance's member, or `None` while its host is not one.
    ///
    /// # Errors
    ///
    /// Returns the store's failure.
    #[cfg(feature = "test-utils")]
    pub fn log(&self) -> Result<Option<Log>, Error> {
        use schema::database::Offset;
        let Some(member) = self.shared.member() else {
            return Ok(None);
        };
        let view = member.store.view();
        let offset = view.offset()?;
        let epochs = view.epochs(Offset::ZERO, offset)?;
        let epochs = epochs.into_iter().map(|(first, epoch)| (first, epoch.0));
        let (mut events, mut reached) = (Vec::new(), Offset::ZERO);
        while reached < offset {
            let (page, next) = view.log(reached, offset)?;
            events.extend(page);
            reached = next;
        }
        Ok(Some(Log {
            follower: member.role == member::Role::Follower,
            state: self.shared.state.borrow().clone(),
            offset,
            epochs: epochs.collect(),
            events,
        }))
    }
}

/// Returns `time` as the time since the Unix epoch, zero for a time before it.
pub(crate) fn since_epoch(time: SystemTime) -> Duration {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use bytes::Bytes;
    use futures::StreamExt as _;
    use identity::{Credential, EndpointId, Names};
    use kernel::{Directories, Kernel};
    use object_store::memory::InMemory;
    use schema::database::{Database as _, Hash, Put, Start, Topic};
    use schema::declaration::Envelope;
    use schema::kernel::Diagnostic;
    use schema::test::{CLOUD, LOCKET, declaration, root};
    use schema::{Event as _, Principal, native};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_lone_primary_begins_appends_and_reads_back() {
        let directory = tempfile::tempdir().expect("a directory");
        let names = Names {
            locket: LOCKET,
            host: CLOUD,
        };
        let credential = Credential::new(&root(0), names, None);
        let network = net::Network::new(0);
        let endpoint = network.endpoint(EndpointId::from(credential.seed().id()), BTreeSet::new());
        let directories = Directories {
            root: directory.path().join("root"),
            state: directory.path().join("state"),
        };
        let database = Database::new(
            Some(CLOUD),
            directories.state.join(native::DATABASE.as_str()),
            Arc::new(InMemory::new()),
        );
        let kernel = Kernel::host(credential, endpoint, directories)
            .native(native::DATABASE, database.clone())
            .start()
            .await
            .expect("the kernel starts");
        let (envelope, body) = Envelope::seal(&declaration(), &root(0).child(&LOCKET));
        kernel
            .declare(envelope, body)
            .expect("the declaration applies");
        let client = database.client(Principal::Operator);
        let author = Principal::Component(schema::Placement {
            component: native::KERNEL,
            site: schema::Site::Host(CLOUD),
        });
        let line = Diagnostic {
            component: native::KERNEL,
            line: "a line".to_owned(),
            lost: 0,
        };
        let lines = Topic::<Diagnostic, Client>::from(database.client(author));
        let appended = tokio::time::timeout(Duration::from_secs(60), lines.publish(&line)).await;
        let offset = appended
            .expect("the primary begins within a minute")
            .expect("appended");
        let newest = lines.newest().await.expect("read");
        assert_eq!(
            newest.map(|record| (record.offset, record.value)),
            Some((offset, Some(line)))
        );
        let body = || futures::stream::iter([Ok(Bytes::from_static(b"body"))]).boxed();
        let put = Put::publish(&Diagnostic {
            component: native::KERNEL,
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
        assert!(offsets.len() >= 2, "{offsets:?}");
        kernel.stop().await;
    }
}
