//! The native component `kernel`: the requests it handles, [`Declare`] and [`Declared`], and its
//! own work with the database. It stores each newer declaration published on the topic of
//! [`Envelope`], and on a host it publishes the kernel's status, including its endpoint's
//! addresses, on the topic of [`Status`], and its components' diagnostics on the topic of
//! [`Diagnostic`]. It reaches the database as any component does, through its connections
//! ([`Database`]).

use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::BackoffBuilder as _;
use bytes::Bytes;
use futures::{StreamExt as _, TryStreamExt as _};
use schema::database::{Database as _, Followed, Position, Record, Start, Table, Topic};
use schema::declaration::{Envelope, Signed};
use schema::kernel::{Declare, Declared, Diagnostic, Status, host};
use schema::{Event as _, Name, Request, Result, native};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::inner::{Inner, Stored};
use crate::instance::WAITS;
use crate::refused::Refused;
use crate::wire::Head;
use crate::{Database, Message};

/// The interval at which a host's kernel publishes its status while nothing changes.
const STATUS: Duration = Duration::from_secs(60);

/// Handles `message`, the values of `request` to `kernel`. For [`Declare`], stores the
/// declaration it contains and responds with the kernel's status. For [`Declared`], responds with
/// the declarations the kernel stores, once the newest one's serial is above its `after`.
///
/// # Errors
///
/// Returns [`Error::Reject`] if the request is neither, if its values do not decode as the
/// request's type, or if the declaration cannot be stored; and [`Error::Retry`] if the kernel
/// is dropped while the request waits.
pub(crate) async fn handle(inner: &Inner, request: &Head, message: Message) -> Result<Message> {
    let unhandled = || Refused::Unhandled {
        component: native::KERNEL,
        interface: request.interface.clone(),
        function: request.function.clone(),
    };
    if !Declare::INTERFACE.serves(&request.interface) {
        return Err(unhandled().into());
    }
    match request.function.as_str() {
        Declare::FUNCTION => {
            inner.declare(schema::decode::<Declare>(&message.value)?.into())?;
            Ok(Message::from(schema::encode(&host::Status::from(
                &inner.status(),
            ))))
        }
        Declared::FUNCTION => {
            let Declared { after } = schema::decode(&message.value)?;
            if let Some(after) = after {
                let newer =
                    |stored: &Stored| stored.newest().is_some_and(|newest| newest.serial > after);
                let mut stored = inner.watch_stored();
                let waited = stored.wait_for(newer).await;
                waited.map_err(|_| Refused::Stopped)?;
            }
            let stored = inner.stored().into_iter().map(<(Envelope, Vec<u8>)>::from);
            Ok(Message::from(schema::encode(&stored.collect::<Vec<_>>())))
        }
        _ => Err(unhandled().into()),
    }
}

/// Stores in `inner` each newer declaration published on the topic of [`Envelope`], as read from
/// `database`, as the kernel reaches it: first the newest, then each one as it is published. Where
/// the database refuses the kernel or does not return a declaration's file, it reads the newest one
/// again after a wait. It does so at once where the kernel stores another declaration, as reported
/// by `stored`, which may place the database on another host. Returns once the kernel is dropped.
pub(crate) async fn read(
    inner: Weak<Inner>,
    database: Database,
    mut stored: watch::Receiver<Stored>,
) {
    let mut waits = WAITS.build();
    loop {
        let failed = async {
            let error = follow(&inner, &database).await;
            tracing::debug!("failed to read the published declaration: {error}");
            let wait = waits.next().expect("the waits are without end");
            tokio::time::sleep(wait).await;
        };
        let changed = tokio::select! {
            biased;
            changed = stored.changed() => changed,
            () = failed => continue,
        };
        if changed.is_err() {
            return;
        }
        waits = WAITS.build();
    }
}

/// Stores in `inner` each newer declaration published in `database`, until it fails to read one,
/// and returns why.
async fn follow(inner: &Weak<Inner>, database: &Database) -> schema::Error {
    let mut published = Topic::<Envelope, _>::from(database.clone()).pages(Start::Newest);
    loop {
        let page = match published.next().await {
            Ok(page) => page,
            Err(error) => return error,
        };
        for event in page.events {
            if let Err(error) = apply(inner, database, event).await {
                return error;
            }
        }
    }
}

/// Stores in `inner` the declaration in `event`: its envelope, and its body, the event's file, as
/// read from `database`. Reads no file for an event without both, for a serial the kernel already
/// stores or has passed, or for an envelope that the locket's key did not sign.
///
/// # Errors
///
/// Returns the database's error if it fails to read the file, which leaves the declaration to be
/// read again.
async fn apply(inner: &Weak<Inner>, database: &Database, event: Record) -> Result<()> {
    let position = event.position;
    let envelope = event.value.as_deref().map(schema::decode::<Envelope>);
    let (Some(Ok(envelope)), Some(_)) = (envelope, event.file) else {
        return Ok(());
    };
    let checked =
        (inner.upgrade()).map(|inner| (inner.newest(), envelope.verify(&inner.identity.locket())));
    let Some((newest, signed)) = checked else {
        return Ok(());
    };
    if newest.is_some_and(|newest| envelope.serial <= newest) {
        return Ok(());
    }
    if let Err(error) = signed {
        tracing::debug!("the published declaration is not signed by the locket's key: {error}");
        return Ok(());
    }
    let body = database.file(&Envelope::TOPIC, position).await?;
    let body = body.try_collect::<Vec<Bytes>>().await?.concat();
    if let Some(inner) = inner.upgrade()
        && let Err(error) = inner.declare(Signed { envelope, body })
    {
        tracing::debug!("failed to apply the published declaration: {error}");
    }
    Ok(())
}

/// Publishes the status of `inner` on the topic of [`Status`], as the kernel, whenever the
/// database's latest status for the host differs from the kernel's current status. It checks at
/// start, at each change to what the kernel runs (signaled through `changed`), at each change to
/// the endpoint's addresses or to the state of a native component, and at each later event for the
/// host in the database, whose key it follows. While publishing fails,
/// it retries with backoff. It also publishes every [`STATUS`]. Returns once the kernel stops or is
/// dropped.
pub(crate) async fn publish_status(inner: Weak<Inner>, changed: Arc<Notify>, database: Database) {
    let Some((mut readdressed, mut natives)) = inner.upgrade().map(|inner| {
        let readdressed = inner.endpoint.watch_addresses();
        let natives = inner.natives.values().map(|native| {
            futures::stream::unfold(native.state(), |mut state| async move {
                state.changed().await.ok()?;
                Some(((), state))
            })
        });
        (
            readdressed,
            futures::stream::select_all(natives.map(futures::StreamExt::boxed)),
        )
    }) else {
        return;
    };
    let Some(host) = running(&inner).map(|status| status.host) else {
        return;
    };
    let statuses = Topic::<Status, Database>::from(database);
    let mut logged: Option<Followed<Status, Database>> = None;
    let mut published: Option<(Position, Status)> = None;
    let mut every = tokio::time::interval_at(tokio::time::Instant::now() + STATUS, STATUS);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut due = true;
    let mut waits = WAITS.build();
    loop {
        let Some(status) = running(&inner) else {
            return;
        };
        let mut retry = None;
        let table = logged.as_ref().map(Followed::table);
        if due || !holds(table, published.as_ref(), &status) {
            match statuses.set(&status).await {
                Ok(position) => {
                    published = Some((position, status));
                    due = false;
                    waits = WAITS.build();
                }
                Err(error) => {
                    tracing::debug!("failed to publish status: {error}");
                    retry = Some(waits.next().expect("the waits are without end"));
                }
            }
        }
        let retried = async {
            match retry {
                Some(wait) => tokio::time::sleep(wait).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = changed.notified() => {}
            Some(_) = readdressed.next() => {}
            Some(()) = natives.next() => {}
            folded = fold(&statuses, &host, &mut logged) => if let Err(error) = folded {
                tracing::debug!("failed to read status: {error}");
                let wait = waits.next().expect("the waits are without end");
                tokio::time::sleep(wait).await;
                logged = None;
            },
            _ = every.tick() => due = true,
            () = retried => {}
        }
    }
}

/// Returns the status of the kernel `inner`, or `None` if it has stopped or been dropped.
fn running(inner: &Weak<Inner>) -> Option<Status> {
    let inner = inner.upgrade().filter(|inner| !inner.is_stopped())?;
    Some(inner.status())
}

/// Folds the next of `host`'s statuses on `statuses` into `logged`, or, if that is `None`, its
/// newest one. Cancel safe.
async fn fold(
    statuses: &Topic<Status, Database>,
    host: &Name,
    logged: &mut Option<Followed<Status, Database>>,
) -> Result<()> {
    match logged {
        Some(logged) => logged.changed().await,
        None => {
            *logged = Some(statuses.follow_key(host).await?);
            Ok(())
        }
    }
}

/// Returns whether the database's newest status for `status`'s host equals `status`. The latest is
/// the newer, by position, of the host's event folded in `logged` and the status `published`
/// appended.
fn holds(
    logged: Option<&Table<Status>>,
    published: Option<&(Position, Status)>,
    status: &Status,
) -> bool {
    let folded = (logged.and_then(|logged| logged.get(status.host.as_str())))
        .and_then(|event| Some((event.position, event.value.as_ref()?)));
    let appended = published.map(|(position, status)| (*position, status));
    let newest = folded
        .into_iter()
        .chain(appended)
        .max_by_key(|(position, _)| *position);
    newest.is_some_and(|(_, newest)| newest == status)
}

/// Publishes each diagnostic received from `lines` on the topic of [`Diagnostic`], as the kernel
/// `inner`. A diagnostic that fails to publish is lost with the lines lost before it, and the
/// component's next diagnostic counts them ([`Inner::lose`]).
pub(crate) async fn publish_diagnostics(
    inner: Weak<Inner>,
    mut lines: mpsc::Receiver<Diagnostic>,
    database: Database,
) {
    let diagnostics = Topic::<Diagnostic, Database>::from(database);
    while let Some(diagnostic) = lines.recv().await {
        if let Err(error) = diagnostics.publish(&diagnostic).await {
            tracing::debug!("failed to publish a diagnostic: {error}");
            if let Some(inner) = inner.upgrade() {
                inner.lose(&diagnostic.component, diagnostic.lost + 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use futures::future::BoxFuture;
    use identity::{Locket, Seed};
    use schema::Error;
    use schema::database::{File, Hash, Next, Page, Put, ReadFile};
    use schema::test::{CLOUD, LOCKET, declaration, root};

    use super::*;

    /// A database that has published `published` as the newest declaration, and fails the first
    /// read of its file, as one whose host stops does.
    struct Published {
        published: Signed,
        /// The number of reads of the file so far.
        reads: Arc<AtomicUsize>,
    }

    impl crate::Native for Published {
        fn handle(
            &self,
            _: schema::Principal,
            _: &schema::Interface,
            function: &str,
            _: Message,
        ) -> BoxFuture<'static, Result<Message>> {
            let Signed { envelope, body } = self.published.clone();
            let answered = match function {
                Next::FUNCTION => {
                    let event = Record {
                        position: Position::from(1),
                        key: None,
                        value: Some(schema::encode(&envelope)),
                        file: Some(File {
                            hash: Hash::of(&body),
                            size: u64::try_from(body.len()).expect("a file's size fits a u64"),
                        }),
                        by: schema::Principal::Operator,
                        time: 0,
                        cause: None,
                    };
                    let page = Page {
                        events: vec![event],
                        next: Position::from(1),
                        last: true,
                    };
                    Ok(Message::from(schema::encode(&page)))
                }
                ReadFile::FUNCTION if self.reads.fetch_add(1, SeqCst) == 0 => {
                    Err(Error::Retry("the database closed".to_owned()))
                }
                ReadFile::FUNCTION => Ok(Message {
                    value: schema::encode(&()),
                    streams: vec![futures::stream::iter([Ok(Bytes::from(body))]).boxed()],
                }),
                _ => Err(Error::Reject(format!("no function `{function}`"))),
            };
            Box::pin(std::future::ready(answered))
        }

        fn state(&self) -> watch::Receiver<schema::kernel::State> {
            watch::Sender::new(schema::kernel::State::Running).subscribe()
        }

        fn close(&self) -> BoxFuture<'static, ()> {
            Box::pin(std::future::ready(()))
        }
    }

    /// Runs a kernel for a minute with the canonical declaration, and with a newer one that
    /// `signer` signed published in its database. Returns the serial it then applies, and the
    /// number of times it read the published declaration's file.
    async fn published(signer: &Seed<Locket>) -> (Option<u64>, usize) {
        let mut newer = declaration();
        newer.serial += 1;
        let reads = Arc::default();
        let database = Published {
            published: Envelope::seal(&newer, signer),
            reads: Arc::clone(&reads),
        };
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let kernel = crate::fixture::host(&network, directory.path(), CLOUD)
            .native(native::DATABASE, |_| database)
            .start()
            .await
            .expect("the kernel starts");
        kernel
            .declare(Envelope::seal(&declaration(), &root(0).child(&LOCKET)))
            .expect("the declaration applies");
        tokio::time::sleep(Duration::from_secs(60)).await;
        let applied = kernel.declaration().map(|declaration| declaration.serial);
        (applied, reads.load(SeqCst))
    }

    #[tokio::test(start_paused = true)]
    async fn a_published_declaration_whose_file_fails_to_read_is_read_again() {
        let applied = published(&root(0).child(&LOCKET)).await;
        assert_eq!(applied, (Some(declaration().serial + 1), 2));
    }

    #[tokio::test(start_paused = true)]
    async fn the_file_of_a_declaration_that_the_lockets_key_did_not_sign_is_not_read() {
        let applied = published(&root(1).child(&LOCKET)).await;
        assert_eq!(applied, (Some(declaration().serial), 0));
    }

    #[tokio::test(start_paused = true)]
    async fn a_kernel_without_a_database_answers_retry_to_its_importers() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let kernel = crate::fixture::host(&network, directory.path(), CLOUD)
            .start()
            .await
            .expect("the kernel starts");
        kernel
            .declare(Envelope::seal(&declaration(), &root(0).child(&LOCKET)))
            .expect("the declaration applies");
        let database = kernel.database(&native::KERNEL);
        let puts = vec![Put::set(&kernel.inner.status())];
        let appended = database.append(&Status::TOPIC, puts, None).await;
        assert_matches!(appended, Err(Error::Retry(_)));
        let read = database.file(&Envelope::TOPIC, Position::from(1)).await;
        assert_matches!(read.err(), Some(Error::Retry(_)));
    }
}
