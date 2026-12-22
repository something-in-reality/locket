//! The native component `kernel`: the requests it handles, [`Declare`] and [`Declared`], and its
//! own work with the database. It stores each newer declaration published on the topic of
//! [`Envelope`], and on a host it publishes the kernel's status, including its endpoint's
//! addresses, on the topic of [`Status`], and its components' diagnostics on the topic of
//! [`Diagnostic`]. It reaches the database as any component does, through its connections
//! ([`database`]).

use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::BackoffBuilder as _;
use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{StreamExt as _, TryStreamExt as _};
use schema::database::{
    Append, Conflict, Database as _, Followed, Hash, Item, Offset, Put, Read, Record, Start,
    Subscribe, Table, Topic,
};
use schema::declaration::{Envelope, Signed};
use schema::kernel::{Declare, Declared, Diagnostic, Status, host};
use schema::{Error, Event as _, Name, Request, Result, TopicName, native};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::MissedTickBehavior;

use crate::Message;
use crate::inner::{Connected, Inner, Stored};
use crate::instance::WAITS;
use crate::refused::Refused;
use crate::wire::Head;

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

/// Returns the database as the kernel `inner` reaches it: each operation a request of
/// `locket:database/read` or `locket:database/write` through the connections of its own
/// component, `kernel`, which the kernel admits as it admits any component's.
pub(crate) fn database(inner: &Inner) -> Connected {
    inner.connected(&native::KERNEL, &Subscribe::INTERFACE)
}

impl Connected {
    /// Sends `request` to the target of its interface and returns the response.
    async fn request<R: Request>(&self, request: Message<R>) -> Result<Message<R::Response>> {
        let request = request.map(|value| schema::encode(&value));
        let response = self.to(R::INTERFACE).call(R::FUNCTION, request).await?;
        Ok(response.try_map(|value| schema::decode(&value))?)
    }
}

/// Returns the one stream of `response`.
///
/// # Errors
///
/// Returns [`Error::Retry`] if it has none, as the database's instances do for the same answer:
/// a request sent again may be answered with its stream.
fn stream<T>(response: Message<T>) -> Result<BoxStream<'static, Result<Bytes>>> {
    let unstreamed = || Error::Retry("the database answered no stream".into());
    response.streams.into_iter().next().ok_or_else(unstreamed)
}

impl schema::database::Database for Connected {
    type Error = Error;
    type Items = BoxStream<'static, Result<Item>>;
    type Contents = BoxStream<'static, Result<Bytes>>;

    async fn append(
        &self,
        topic: &TopicName,
        puts: Vec<Put<Self::Contents>>,
    ) -> Result<std::result::Result<Offset, Conflict>> {
        let mut streams = Vec::new();
        let puts = (puts.into_iter())
            .map(|put| put.map_body(|body| streams.push(body)))
            .collect();
        let request = Message {
            value: Append {
                topic: topic.to_string(),
                puts,
            },
            streams,
        };
        Ok(self.request(request).await?.value)
    }

    async fn subscribe(
        &self,
        topic: &TopicName,
        key: Option<&str>,
        start: Start,
    ) -> Result<Self::Items> {
        let request = Subscribe {
            topic: topic.to_string(),
            key: key.map(str::to_owned),
            start,
        };
        let response = self.request(Message::from(request)).await?;
        Ok(net::unframed(stream(response)?))
    }

    async fn read(&self, topic: &TopicName, hash: &Hash) -> Result<Self::Contents> {
        let request = Read {
            topic: topic.to_string(),
            hash: *hash,
        };
        stream(self.request(Message::from(request)).await?)
    }

    fn undecodable(topic: &TopicName, bookmark: Offset, error: &postcard::Error) {
        tracing::warn!("an event of `{topic}` at or before {bookmark} is not its type: {error}");
    }

    fn is_transient(error: &Error) -> bool {
        error.is_transient()
    }
}

/// Stores in `inner` each newer declaration published on the topic of [`Envelope`], as read from
/// `database`, as the kernel reaches it: first the newest, then each one as it is published.
/// Subscribes again, with backoff, if the database refuses or ends the subscription or fails to
/// read a declaration's body, so the newest declaration is read again; a wait ends early once the
/// kernel stores another declaration, as reported by `stored`. Returns once the kernel is dropped.
pub(crate) async fn read(
    inner: Weak<Inner>,
    database: Connected,
    mut stored: watch::Receiver<Stored>,
) {
    let published = Topic::<Envelope, Connected>::from(database.clone());
    let mut waits = WAITS.build();
    loop {
        let subscribed = tokio::select! {
            biased;
            changed = stored.changed() => match changed {
                Ok(()) => continue,
                Err(_) => return,
            },
            subscribed = published.subscribe(Start::Newest) => subscribed,
        };
        let mut newest = match subscribed {
            Ok(newest) => Some(newest),
            Err(error) => {
                tracing::debug!("failed to read the declaration: {error}");
                None
            }
        };
        while let Some(newest) = &mut newest {
            let item = tokio::select! {
                biased;
                changed = stored.changed() => match changed {
                    Ok(()) => continue,
                    Err(_) => return,
                },
                item = newest.next() => item,
            };
            match item {
                Some(Ok(Item::Event(event))) => match apply(&inner, &database, event).await {
                    Ok(()) => waits = WAITS.build(),
                    Err(error) => {
                        tracing::debug!("failed to read the published declaration: {error}");
                        break;
                    }
                },
                Some(Ok(Item::Bookmark(_))) => {}
                Some(Err(error)) => tracing::debug!("failed to read the declaration: {error}"),
                None => break,
            }
        }
        let wait = waits.next().expect("the waits are without end");
        tokio::select! {
            biased;
            () = tokio::time::sleep(wait) => {}
            changed = stored.changed() => if changed.is_err() {
                return;
            },
        }
    }
}

/// Stores in `inner` the declaration in `event`: its envelope, and its body as read from
/// `database`. Reads no body for an event without both, for a serial the kernel already stores or
/// has passed, or for an envelope that the locket's key did not sign.
///
/// # Errors
///
/// Returns the database's error if it fails to read the body, which leaves the declaration to be
/// read again.
async fn apply(inner: &Weak<Inner>, database: &Connected, event: Record) -> Result<()> {
    let envelope = event.value.as_deref().map(schema::decode::<Envelope>);
    let (Some(Ok(envelope)), Some(body)) = (envelope, event.body) else {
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
    let body = contents(database, &body.hash).await?;
    if let Some(inner) = inner.upgrade()
        && let Err(error) = inner.declare(Signed { envelope, body })
    {
        tracing::debug!("failed to apply the published declaration: {error}");
    }
    Ok(())
}

/// Returns the body of a published declaration whose hash is `hash`, read whole from `database`.
async fn contents(database: &Connected, hash: &Hash) -> Result<Vec<u8>> {
    let chunks: Vec<Bytes> = database
        .read(&Envelope::TOPIC, hash)
        .await?
        .try_collect()
        .await?;
    Ok(chunks.concat())
}

/// Publishes the status of `inner` on the topic of [`Status`], as the kernel, whenever the
/// database's latest status for the host differs from the kernel's current status. It checks at
/// start, at each change to what the kernel runs (signaled through `changed`), at each change to
/// the endpoint's addresses or to the state of a native component, and at each later event for the
/// host in the database, which it reads by subscribing to the host's key. While publishing fails,
/// it retries with backoff. It also publishes every [`STATUS`]. Returns once the kernel stops or is
/// dropped.
pub(crate) async fn publish_status(inner: Weak<Inner>, changed: Arc<Notify>, database: Connected) {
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
    let statuses = Topic::<Status, Connected>::from(database);
    let mut logged: Option<Followed<Status, Connected>> = None;
    let mut published: Option<(Offset, Status)> = None;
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
                Ok(offset) => {
                    published = Some((offset, status));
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
            folded = follow(&statuses, &host, &mut logged) => if let Err(error) = folded {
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

/// Folds `host`'s statuses on `statuses` into `logged` up to the next bookmark. If `logged` is
/// `None`, starts from the topic's current state. Cancel safe: a subscription dropped before it
/// is folded is created again.
async fn follow(
    statuses: &Topic<Status, Connected>,
    host: &Name,
    logged: &mut Option<Followed<Status, Connected>>,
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
/// the newer, by offset, of the host's event folded in `logged` and the status `published`
/// appended.
fn holds(
    logged: Option<&Table<Status>>,
    published: Option<&(Offset, Status)>,
    status: &Status,
) -> bool {
    let folded = (logged.and_then(|logged| logged.get(status.host.as_str())))
        .and_then(|event| Some((event.offset, event.value.as_ref()?)));
    let appended = published.map(|(offset, status)| (*offset, status));
    let newest = folded
        .into_iter()
        .chain(appended)
        .max_by_key(|(offset, _)| *offset);
    newest.is_some_and(|(_, newest)| newest == status)
}

/// Publishes each diagnostic received from `lines` on the topic of [`Diagnostic`], as the kernel
/// `inner`. A diagnostic that fails to publish is lost with the lines lost before it, and the
/// component's next diagnostic counts them ([`Inner::lose`]).
pub(crate) async fn publish_diagnostics(
    inner: Weak<Inner>,
    mut lines: mpsc::Receiver<Diagnostic>,
    database: Connected,
) {
    let diagnostics = Topic::<Diagnostic, Connected>::from(database);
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

    use schema::test::{CLOUD, LOCKET, declaration, root};

    use super::*;

    /// A database that has published `published` as the newest declaration, and fails the first
    /// read of its body, as it does while the body's bucket does not answer.
    struct Published {
        published: Signed,
        /// The number of reads of the body so far.
        reads: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl crate::Native for Published {
        fn add_to_linker(
            &self,
            _: &mut wasmtime::component::Linker<crate::State>,
        ) -> wasmtime::Result<()> {
            Ok(())
        }

        fn handle(
            &self,
            _: schema::Principal,
            _: &schema::Interface,
            function: &str,
            _: Message,
        ) -> futures::future::BoxFuture<'static, Result<Message>> {
            use std::sync::atomic::Ordering;

            let Signed { envelope, body } = self.published.clone();
            let streamed = |stream| Message {
                value: schema::encode(&()),
                streams: vec![stream],
            };
            let answered = match function {
                Subscribe::FUNCTION => {
                    let event = Record {
                        topic: Envelope::TOPIC,
                        offset: Offset::from(1),
                        key: None,
                        value: Some(schema::encode(&envelope)),
                        body: Some(schema::database::Body {
                            hash: Hash::of(&body),
                            size: u64::try_from(body.len()).expect("a body's size fits a u64"),
                        }),
                        author: schema::Principal::Operator,
                        time: 0,
                    };
                    let items = [Item::Event(event), Item::Bookmark(Offset::from(1))];
                    let items = futures::stream::iter(items).chain(futures::stream::pending());
                    Ok(streamed(net::framed(items)))
                }
                Read::FUNCTION if self.reads.fetch_add(1, Ordering::SeqCst) == 0 => {
                    Err(Error::Retry("the bucket does not answer".to_owned()))
                }
                Read::FUNCTION => {
                    let bytes = futures::stream::iter([Ok(Bytes::from(body))]);
                    Ok(streamed(bytes.boxed()))
                }
                _ => Err(Error::Reject(format!("no function `{function}`"))),
            };
            Box::pin(std::future::ready(answered))
        }

        fn state(&self) -> watch::Receiver<schema::kernel::State> {
            watch::Sender::new(schema::kernel::State::Running).subscribe()
        }

        fn close(&self) -> futures::future::BoxFuture<'static, ()> {
            Box::pin(std::future::ready(()))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_published_declaration_whose_body_fails_to_read_is_read_again() {
        let locket = root(0).child(&LOCKET);
        let mut newer = declaration();
        newer.serial += 1;
        let reads = Arc::default();
        let database = Published {
            published: Envelope::seal(&newer, &locket),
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
            .declare(Envelope::seal(&declaration(), &locket))
            .expect("the declaration applies");
        tokio::time::sleep(Duration::from_secs(60)).await;
        let applied = kernel.declaration().map(|declaration| declaration.serial);
        assert_eq!(applied, Some(newer.serial));
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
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
        let database = database(&kernel.inner);
        let line = Diagnostic {
            component: native::KERNEL,
            line: "a line".to_owned(),
            lost: 0,
        };
        let puts = vec![Put::publish(&line)];
        let appended = database.append(&Diagnostic::TOPIC, puts).await;
        assert_matches!(appended, Err(Error::Retry(_)));
        let subscribed = database
            .subscribe(&Envelope::TOPIC, None, Start::Newest)
            .await;
        assert_matches!(subscribed.err(), Some(Error::Retry(_)));
    }
}
