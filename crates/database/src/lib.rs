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
//! when a declaration names it. Every other host's instance, and the operator's, forwards each
//! operation to the primary. Every message between two instances is a request from `database` on
//! one host to `database` on the other, on `locket:database/peer`, which the kernel delivers
//! ([`Handle::send`], [`kernel::Native::handle`]). The instance applies the declaration its kernel
//! admits requests by ([`Handle::declarations`]).
//!
//! # Operations
//!
//! A [`Client`] is the database as one principal accesses it, through the operations of
//! [`schema::database::Database`]: `append`, admitted by the primary by the author's connections;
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
//! let kernel = Kernel::host(credential, endpoint, directories)
//!     .native(native::DATABASE, Database::new)
//!     .start()
//!     .await?;
//! let database = kernel.native::<Database>(&native::DATABASE);
//! # Ok(())
//! # }
//! ```

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use kernel::Handle;
use object_store::ObjectStore;
use parking_lot::Mutex;
use schema::declaration::Declaration;
use schema::kernel::State;
use schema::{Name, Principal, Site};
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
pub use error::{Error, Failed, Refused};

use bodies::{Bodies, Disk};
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
/// and otherwise a client of the primary. The kernel creates it as it starts
/// ([`kernel::Builder::native`]). Clones share it.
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
    /// The kernel that runs the instance.
    pub(crate) kernel: Handle,
    /// The host the instance runs on, or `None` on the operator's kernel.
    pub(crate) host: Option<Name>,
    /// The instance's directory, where a member keeps its store.
    pub(crate) directory: PathBuf,
    /// Where the instance's members keep bodies, on the host's disk where the locket has no
    /// bucket, or `None` on the operator's kernel, which runs no member.
    pub(crate) bodies: Option<Arc<Bodies>>,
    /// The member the instance runs, while the declaration makes its host one.
    pub(crate) member: watch::Sender<Option<Arc<Member>>>,
    /// The instance's state, as its host's status reports it.
    pub(crate) state: watch::Sender<State>,
    /// The task that starts and stops the member as declarations are applied.
    supervisor: Mutex<Option<AbortOnDropHandle<()>>>,
}

impl Shared {
    /// Returns the declaration the instance applies: the one its kernel admits requests by.
    pub(crate) fn declaration(&self) -> Option<Arc<Declaration>> {
        self.kernel.declarations().borrow().clone()
    }

    /// Returns a receiver of each declaration the instance applies.
    pub(crate) fn declarations(&self) -> watch::Receiver<Option<Arc<Declaration>>> {
        self.kernel.declarations()
    }

    /// Returns the member the instance runs, if its host is one.
    pub(crate) fn member(&self) -> Option<Arc<Member>> {
        self.member.borrow().clone()
    }
}

impl Database {
    /// Returns the database of the kernel that `kernel` reaches. It applies each declaration the
    /// kernel applies, and runs the primary or a follower while one makes its host one. A member
    /// keeps its store in `store` in its directory ([`Handle::directory`]) and, when the locket
    /// has no bucket, its bodies in `bodies` there.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub fn new(kernel: Handle) -> Database {
        let disk = Disk::Directory(kernel.directory().join("bodies"));
        Database::on(kernel, disk)
    }

    /// Returns the database of the kernel that `kernel` reaches, as [`Database::new`] does, but
    /// keeping its bodies on `disk` instead of in its directory, as a simulation's hosts do.
    ///
    /// # Panics
    ///
    /// Panics outside a tokio runtime.
    pub fn with_disk(kernel: Handle, disk: Arc<dyn ObjectStore>) -> Database {
        Database::on(kernel, Disk::Store(disk))
    }

    /// Returns the database of the kernel that `kernel` reaches, which keeps its bodies on
    /// `disk`.
    fn on(kernel: Handle, disk: Disk) -> Database {
        let host = match kernel.site() {
            Site::Host(host) => Some(host.clone()),
            Site::Operator => None,
        };
        let bodies = (host.clone()).map(|host| Arc::new(Bodies::new(host, disk)));
        let shared = Arc::new(Shared {
            directory: kernel.directory().to_owned(),
            kernel,
            host,
            bodies,
            member: watch::Sender::new(None),
            state: watch::Sender::new(State::Running),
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

/// Runs the blocking function `f` on the calling task's thread and returns its result. On a
/// multi-threaded runtime, the thread's other tasks are first moved to another worker
/// ([`tokio::task::block_in_place`]). On a single-threaded runtime, which cannot move them, and
/// outside a runtime, it runs in place.
pub(crate) fn blocking<T>(f: impl FnOnce() -> T) -> T {
    use tokio::runtime::{Handle, RuntimeFlavor};

    match Handle::try_current().map(|handle| handle.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// Returns `time` as the time since the Unix epoch, zero for a time before it.
pub(crate) fn since_epoch(time: SystemTime) -> Duration {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering::SeqCst;
    use std::time::Duration;

    use bytes::Bytes;
    use futures::StreamExt as _;
    use futures::stream::BoxStream;
    use identity::{Credential, EndpointId, Names};
    use kernel::{Directories, Kernel};
    use object_store::memory::InMemory;
    use object_store::{
        CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta,
        ObjectStoreExt as _, PutMultipartOptions, PutOptions, PutPayload, PutResult,
    };
    use schema::database::{Database as _, Hash, Put, Start, Topic};
    use schema::declaration::{Bucket, Envelope, Signed};
    use schema::kernel::{Diagnostic, Status};
    use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET, declaration, root};
    use schema::{Event as _, Principal, Retention, native};

    use super::*;

    /// Starts the kernel of `host` in the canonical locket on `network`, with its database, which
    /// keeps its files under `directory` and its bodies on `disk`.
    async fn started(
        network: &net::Network,
        directory: &Path,
        host: Name,
        disk: Arc<dyn ObjectStore>,
    ) -> (Kernel, Database) {
        let directory = directory.join(host.as_str());
        let names = Names {
            locket: LOCKET,
            host: host.clone(),
        };
        let credential = Credential::new(&root(0), names, None);
        let endpoint = network.endpoint(EndpointId::from(credential.seed().id()), BTreeSet::new());
        let directories = Directories {
            root: directory.join("root"),
            state: directory.join("state"),
        };
        let kernel = Kernel::host(credential, endpoint, directories)
            .native(native::DATABASE, |kernel| Database::with_disk(kernel, disk))
            .start()
            .await
            .expect("the kernel starts");
        let database = kernel.native::<Database>(&native::DATABASE);
        let database = database.expect("the kernel runs the database").clone();
        (kernel, database)
    }

    /// Returns a disk in memory.
    fn memory() -> Arc<dyn ObjectStore> {
        Arc::new(InMemory::new())
    }

    /// Returns `declaration` signed by the canonical locket's key.
    fn signed(declaration: &Declaration) -> Signed {
        Envelope::seal(declaration, &root(0).child(&LOCKET))
    }

    /// Returns the diagnostic `line` of the kernel.
    fn line(line: &str) -> Diagnostic {
        Diagnostic {
            component: native::KERNEL,
            line: line.to_owned(),
            lost: 0,
        }
    }

    /// Returns the offset of the last event that the store of `database`'s member holds.
    fn held(database: &Database) -> schema::database::Offset {
        let member = database.shared.member().expect("the host is a member");
        member.store.offset()
    }

    #[tokio::test(start_paused = true)]
    async fn a_lone_primary_begins_appends_and_reads_back() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let (kernel, database) = started(&network, directory.path(), CLOUD, memory()).await;
        kernel
            .declare(signed(&declaration()))
            .expect("the declaration applies");
        let client = database.client(Principal::Operator);
        let author = Principal::Component(schema::Placement {
            component: native::KERNEL,
            site: Site::Host(CLOUD),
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
        let read = Topic::<Diagnostic, Client>::from(database.client(Principal::Operator));
        let newest = read.newest().await.expect("read");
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
            .append(&Diagnostic::TOPIC, vec![put.body(body())])
            .await
            .expect("appended");
        let bodied = appended.expect("no conflict");
        let read = client
            .read(&Diagnostic::TOPIC, &Hash::of(b"body"))
            .await
            .expect("named");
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
        assert!(
            offsets.contains(&offset) && offsets.contains(&bodied),
            "{offsets:?}"
        );
        kernel.stop().await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_append_still_staging_its_body_when_its_primary_is_demoted_is_not_appended() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let (kernel, database) = started(&network, directory.path(), CLOUD, memory()).await;
        kernel
            .declare(signed(&declaration()))
            .expect("the declaration applies");
        let (chunks, body) = futures::channel::mpsc::unbounded();
        let first = Ok(Bytes::from_static(b"first"));
        chunks.unbounded_send(first).expect("the body is read");
        let put = Put::publish(&line("with a body")).body(body.boxed());
        let client = database.client(Principal::Operator);
        let appending =
            tokio::spawn(async move { client.append(&Diagnostic::TOPIC, vec![put]).await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut demoted = declaration();
        demoted.serial += 1;
        (demoted.database, demoted.replicas) = (GUEST, vec![CLOUD]);
        kernel
            .declare(signed(&demoted))
            .expect("the declaration applies");
        tokio::time::sleep(Duration::from_secs(1)).await;
        let role = database.shared.member().map(|member| member.role);
        assert_eq!(role, Some(member::Role::Follower));
        let last = Ok(Bytes::from_static(b"last"));
        chunks.unbounded_send(last).expect("the body is read");
        drop(chunks);
        let appended = appending.await.expect("the append ends");
        assert!(
            appended
                .as_ref()
                .is_err_and(|error| matches!(error, Error::Unavailable(_))),
            "{appended:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_member_whose_store_failed_a_write_opens_it_again_and_takes_the_next() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let (kernel, database) = started(&network, directory.path(), CLOUD, memory()).await;
        kernel
            .declare(signed(&declaration()))
            .expect("the declaration applies");
        let client = database.client(Principal::Operator);
        let topic = Diagnostic::TOPIC;
        let append = |text: &str| client.append(&topic, vec![Put::publish(&line(text))]);
        let before = append("before").await.expect("appended");
        let member = database.shared.member().expect("the primary");
        member.store.poisoned.store(true, SeqCst);
        drop(member);
        let failed = append("while it fails").await;
        assert!(
            failed.as_ref().is_err_and(schema::Transient::is_transient),
            "{failed:?}"
        );
        tokio::time::sleep(Duration::from_secs(10)).await;
        let after = append("after").await.expect("appended");
        assert!(after.expect("no conflict") > before.expect("no conflict"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_follower_stores_each_page_by_the_retention_of_the_newest_declaration() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let mut declared = declaration();
        declared.replicas = vec![GUEST];
        declared.topics.insert(Status::TOPIC, Retention::Compact);
        let (cloud, primary) = started(&network, directory.path(), CLOUD, memory()).await;
        let (guest, follower) = started(&network, directory.path(), GUEST, memory()).await;
        let declare = |declaration: &Declaration| {
            for kernel in [&cloud, &guest] {
                kernel
                    .declare(signed(declaration))
                    .expect("the declaration applies");
            }
        };
        declare(&declared);
        let client = primary.client(Principal::Operator);
        let append = async |version: &str| {
            let status = Status {
                version: version.to_owned(),
                ..schema::test::status(&declaration(), &LAPTOP)
            };
            let appended = client.append(&Status::TOPIC, vec![Put::set(&status)]).await;
            appended.expect("appended").expect("no conflict")
        };
        append("1").await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        declared.serial += 1;
        declared.topics.insert(Status::TOPIC, Retention::Forever);
        declare(&declared);
        tokio::time::sleep(Duration::from_secs(1)).await;
        for version in ["2", "3"] {
            append(version).await;
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
        let kept = |database: &Database| {
            let member = database.shared.member().expect("the host is a member");
            let view = member.store.view();
            let upto = view.offset().expect("read");
            let from = schema::database::Offset::ZERO;
            let kept = view.events(&Status::TOPIC, Some(&LAPTOP), from, upto);
            kept.expect("read").0
        };
        assert_eq!(kept(&primary).len(), 3);
        assert_eq!(kept(&follower), kept(&primary));
    }

    #[tokio::test(start_paused = true)]
    async fn a_bucket_is_reached_with_the_audience_of_the_newest_declaration() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let (_kernel, database) = started(&network, directory.path(), CLOUD, memory()).await;
        let shared = &database.shared;
        let bodies = shared.bodies.as_ref().expect("a host keeps bodies");
        let place = |audience: &str| {
            let bucket = Bucket {
                url: "gs://bodies".to_owned(),
                audiences: BTreeMap::from([(CLOUD, audience.to_owned())]),
            };
            let declaration = Declaration {
                bucket: Some(bucket),
                ..declaration()
            };
            let place = bodies.place(&declaration, &shared.kernel);
            place.expect("a bucket that can be reached").store
        };
        let first = place("one");
        assert!(Arc::ptr_eq(&first, &place("one")));
        assert!(!Arc::ptr_eq(&first, &place("another")));
    }

    #[tokio::test(start_paused = true)]
    async fn a_follower_stops_following_a_primary_its_declaration_no_longer_names() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let mut replicated = declaration();
        replicated.replicas = vec![GUEST];
        let (cloud, primary) = started(&network, directory.path(), CLOUD, memory()).await;
        let (guest, follower) = started(&network, directory.path(), GUEST, memory()).await;
        for kernel in [&cloud, &guest] {
            kernel
                .declare(signed(&replicated))
                .expect("the declaration applies");
        }
        let append = async |text: &str| {
            let client = primary.client(Principal::Operator);
            let appended = client
                .append(&Diagnostic::TOPIC, vec![Put::publish(&line(text))])
                .await;
            appended.expect("appended").expect("no conflict")
        };
        let before = append("before the move").await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(held(&follower) >= before, "the follower follows `cloud`");
        let mut moved = replicated.clone();
        moved.serial += 1;
        moved.database = LAPTOP;
        guest
            .declare(signed(&moved))
            .expect("the declaration applies");
        tokio::time::sleep(Duration::from_secs(1)).await;
        let after = append("after the move").await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert!(
            held(&follower) < after,
            "the follower follows `laptop` alone"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_operation_waiting_for_its_primary_to_begin_is_forwarded_once_another_is_declared() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let mut unbegun = declaration();
        unbegun.replicas = vec![LAPTOP];
        let mut moved = declaration();
        moved.serial += 1;
        moved.database = GUEST;
        let (cloud, database) = started(&network, directory.path(), CLOUD, memory()).await;
        let (guest, _primary) = started(&network, directory.path(), GUEST, memory()).await;
        for kernel in [&cloud, &guest] {
            kernel
                .declare(signed(&unbegun))
                .expect("the declaration applies");
        }
        let kernel = Principal::Component(schema::Placement {
            component: native::KERNEL,
            site: Site::Host(CLOUD),
        });
        let client = database.client(kernel);
        let subscribing = tokio::spawn(async move {
            let topic = Status::TOPIC;
            client.subscribe(&topic, None, Start::All).await.map(drop)
        });
        tokio::time::sleep(Duration::from_secs(10)).await;
        let member = database.shared.member();
        assert!(member.is_none(), "`cloud` waits for `laptop` to begin");
        for kernel in [&cloud, &guest] {
            kernel
                .declare(signed(&moved))
                .expect("the declaration applies");
        }
        let subscribed = tokio::time::timeout(Duration::from_secs(60), subscribing).await;
        assert!(
            matches!(subscribed, Ok(Ok(Ok(())))),
            "the subscription is served by `guest`: {subscribed:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_batch_without_a_body_is_appended_whether_or_not_the_bucket_is_reached() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let (kernel, database) = started(&network, directory.path(), CLOUD, memory()).await;
        let mut unreached = declaration();
        unreached.bucket = Some(Bucket {
            url: "gs://bodies".to_owned(),
            audiences: BTreeMap::new(),
        });
        kernel
            .declare(signed(&unreached))
            .expect("the declaration applies");
        let client = database.client(Principal::Operator);
        let put = || Put::publish(&line("a line"));
        let appended = client.append(&Diagnostic::TOPIC, vec![put()]).await;
        assert!(matches!(appended, Ok(Ok(_))), "{appended:?}");
        let body = futures::stream::iter([Ok(Bytes::from_static(b"body"))]).boxed();
        let appended = client
            .append(&Diagnostic::TOPIC, vec![put().body(body)])
            .await;
        assert!(
            matches!(&appended, Err(error @ Error::Store(_)) if !schema::Transient::is_transient(error)),
            "{appended:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_subscription_whose_primary_lost_its_history_ends_for_now() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let declared = signed(&declaration());
        let (cloud, primary) = started(&network, directory.path(), CLOUD, memory()).await;
        let (guest, remote) = started(&network, directory.path(), GUEST, memory()).await;
        for kernel in [&cloud, &guest] {
            kernel
                .declare(declared.clone())
                .expect("the declaration applies");
        }
        let statuses = Topic::<Status, Client>::from(primary.client(Principal::Operator));
        let status = schema::test::status(&declaration(), &CLOUD);
        for _ in 0..10 {
            statuses.set(&status).await.expect("appended");
        }
        let reader = Principal::Component(schema::Placement {
            component: native::KERNEL,
            site: Site::Host(GUEST),
        });
        let topic = Status::TOPIC;
        let reading = remote.client(reader);
        let subscribed = reading.subscribe(&topic, None, Start::All).await;
        let mut items = subscribed.expect("admitted");
        while let Some(Ok(schema::database::Item::Event(_))) = items.next().await {}
        cloud.stop().await;
        let lost = directory.path().join("lost");
        let (cloud, _primary) = started(&network, &lost, CLOUD, memory()).await;
        cloud.declare(declared).expect("the declaration applies");
        let next = tokio::time::timeout(Duration::from_secs(60), items.next()).await;
        assert!(
            matches!(next, Ok(Some(Err(Error::Rewound { .. })))),
            "{next:?}"
        );
    }

    /// A disk that refuses its first `full` writes for now, as a full disk does, and then writes
    /// as a disk in memory.
    #[derive(Debug, Default)]
    struct Filling {
        disk: InMemory,
        full: AtomicUsize,
    }

    impl fmt::Display for Filling {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "Filling({})", self.disk)
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for Filling {
        async fn put_opts(
            &self,
            location: &object_store::path::Path,
            payload: PutPayload,
            options: PutOptions,
        ) -> object_store::Result<PutResult> {
            let full = |full: usize| full.checked_sub(1);
            if self.full.try_update(SeqCst, SeqCst, full).is_ok() {
                let source = "no space left on the disk".into();
                return Err(object_store::Error::Generic {
                    store: "Filling",
                    source,
                });
            }
            self.disk.put_opts(location, payload, options).await
        }

        async fn put_multipart_opts(
            &self,
            location: &object_store::path::Path,
            options: PutMultipartOptions,
        ) -> object_store::Result<Box<dyn MultipartUpload>> {
            self.disk.put_multipart_opts(location, options).await
        }

        async fn get_opts(
            &self,
            location: &object_store::path::Path,
            options: GetOptions,
        ) -> object_store::Result<GetResult> {
            self.disk.get_opts(location, options).await
        }

        fn delete_stream(
            &self,
            locations: BoxStream<'static, object_store::Result<object_store::path::Path>>,
        ) -> BoxStream<'static, object_store::Result<object_store::path::Path>> {
            self.disk.delete_stream(locations)
        }

        fn list(
            &self,
            prefix: Option<&object_store::path::Path>,
        ) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
            self.disk.list(prefix)
        }

        async fn list_with_delimiter(
            &self,
            prefix: Option<&object_store::path::Path>,
        ) -> object_store::Result<ListResult> {
            self.disk.list_with_delimiter(prefix).await
        }

        async fn copy_opts(
            &self,
            from: &object_store::path::Path,
            to: &object_store::path::Path,
            options: CopyOptions,
        ) -> object_store::Result<()> {
            self.disk.copy_opts(from, to, options).await
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_follower_fetches_a_body_again_while_keeping_it_fails_for_a_transient_cause() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let mut replicated = declaration();
        replicated.replicas = vec![GUEST];
        let filling = Arc::new(Filling {
            disk: InMemory::new(),
            full: AtomicUsize::new(2),
        });
        let (cloud, primary) = started(&network, directory.path(), CLOUD, memory()).await;
        let (guest, _follower) = started(&network, directory.path(), GUEST, filling.clone()).await;
        for kernel in [&cloud, &guest] {
            kernel
                .declare(signed(&replicated))
                .expect("the declaration applies");
        }
        let body = futures::stream::iter([Ok(Bytes::from_static(b"body"))]).boxed();
        let put = Put::publish(&line("with a body")).body(body);
        let client = primary.client(Principal::Operator);
        let appended = client
            .append(&Diagnostic::TOPIC, vec![put])
            .await
            .expect("appended");
        appended.expect("no conflict");
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(filling.full.load(SeqCst), 0, "the disk refused two writes");
        let kept = object_store::path::Path::from(format!("bodies/{}", Hash::of(b"body")));
        let kept = filling.disk.head(&kept).await;
        assert!(kept.is_ok(), "the follower keeps the body: {kept:?}");
    }
}
