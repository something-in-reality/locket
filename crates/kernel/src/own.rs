//! The native component `kernel`: the requests it handles, [`Declare`], [`Declared`], [`Answered`],
//! [`Deploy`], [`Seal`], [`Reseal`] and [`Open`], and its own work. It keeps the declarations it stores
//! those of every other host ([`hand`]). On the database's host it publishes the envelope of each
//! declaration it applies, on the topic of [`Envelope`]. On a host it publishes the kernel's status,
//! including its endpoint's addresses, on the topic of [`Status`]. It reaches the database as any
//! component does ([`Database`]).

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use futures::StreamExt as _;
use identity::{FilesKey, Format as _, Sealed};
use schema::database::{Followed, Position, Table, Topic};
use schema::declaration::{Envelope, Signed};
use schema::kernel::{Answered, Declare, Declared, Deploy, Status};
use schema::key::{Open, Reseal, Seal};
use schema::{Caller, Error, Interface, Name, Request, Result, native};
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, MissedTickBehavior};
use zeroize::Zeroizing;

use crate::inner::Inner;
use crate::instance::{LONGEST, WAITS};
use crate::refused::Refused;
use crate::stored::Stored;
use crate::wire::{Head, Sender};
use crate::{Database, Message};

/// The interval at which a host's kernel publishes its status while nothing changes.
const STATUS: Duration = Duration::from_secs(60);

/// The waits between the calls that keep another host at the newest declaration: one second after the
/// first, doubled up to five. One that somebody just made knows no other host, and starts with what it
/// is handed.
const CALLS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(5))
    .without_max_times();

/// Handles `message`, the values of `request` of `caller` to `kernel`: a [`Declare`]
/// ([`Inner::declare`]), a [`Deploy`] ([`Inner::deploy`]), a [`Seal`] or a [`Reseal`]
/// ([`Inner::files_key`]), an [`Open`] of a user of the kernel's own host ([`Inner::user`]), a
/// [`Declared`], once the newest declaration the kernel stores is not its `after`, or an [`Answered`]
/// ([`Inner::answered`]).
///
/// # Errors
///
/// Returns [`Error::Reject`] if the request is none of them, if its values do not decode as the
/// request's type, or if the declaration, the sealed file or the caller is refused; and
/// [`Error::Retry`] if the kernel is dropped while the request waits.
pub(crate) async fn handle(
    inner: &Inner,
    caller: &Caller,
    request: &Head,
    message: Message,
) -> Result<Message> {
    let of = |interface: Interface, function: &str| {
        interface.serves(&request.interface) && request.function == function
    };
    if of(Declared::INTERFACE, Declared::FUNCTION) {
        let Declared { after } = schema::decode(&message.value)?;
        let mut stored = inner.watch_stored();
        // A kernel that stores none has the empty digest.
        let another = |stored: &Stored| {
            let newest = stored.newest().map(|newest| &newest.digest[..]);
            after
                .as_ref()
                .is_none_or(|after| newest.unwrap_or_default() != after)
        };
        let waited = stored.wait_for(another).await;
        let current = waited.map_err(|_| Refused::Stopped)?.current();
        return Ok(Message::from(schema::encode(&current)));
    }
    if of(Deploy::INTERFACE, Deploy::FUNCTION) {
        let Deploy { envelope, body } = schema::decode(&message.value)?;
        inner.deploy(caller, Signed { envelope, body })?;
        return Ok(Message::from(schema::encode(&())));
    }
    if of(Answered::INTERFACE, Answered::FUNCTION) {
        inner.answered().await?;
        return Ok(Message::from(schema::encode(&())));
    }
    if of(Seal::INTERFACE, Seal::FUNCTION) {
        let Seal { path, value } = schema::decode(&message.value)?;
        let sealed = inner.files_key()?.seal(&path, &value);
        return Ok(Message::from(schema::encode(&sealed.encode())));
    }
    if of(Reseal::INTERFACE, Reseal::FUNCTION) {
        let Reseal {
            path,
            source,
            sealed,
        } = schema::decode(&message.value)?;
        let key = inner.files_key()?;
        let opened = opened(&key, source, &sealed)?;
        return Ok(Message::from(schema::encode(
            &key.seal(&path, &opened).encode(),
        )));
    }
    if of(Open::INTERFACE, Open::FUNCTION) {
        inner.user(caller)?;
        let Open { path, sealed } = schema::decode(&message.value)?;
        let opened = opened(&inner.files_key()?, path, &sealed)?;
        return Ok(Message::from(schema::encode(&*opened)));
    }
    handed(inner, request, &message)
}

/// Returns what `sealed`, the bytes of the locket's file at `path`, holds.
///
/// # Errors
///
/// Returns [`Refused::File`] if it does not open under `key` for `path`.
fn opened(key: &FilesKey, path: String, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, Refused> {
    let opened = Sealed::decode(sealed).and_then(|sealed| key.open(&path, &sealed));
    opened.map_err(|error| Refused::File(path, error))
}

/// Handles `message`, the values of `request` to `kernel`, if it is a [`Declare`].
///
/// # Errors
///
/// Returns [`Error::Reject`] if it is not, if its values do not decode, or if the kernel refuses the
/// declaration.
pub(crate) fn handed(inner: &Inner, request: &Head, message: &Message) -> Result<Message> {
    if !Declare::INTERFACE.serves(&request.interface) || request.function != Declare::FUNCTION {
        return Err(Refused::Unhandled {
            component: native::KERNEL,
            interface: request.interface.clone(),
            function: request.function.clone(),
        }
        .into());
    }
    let Declare { declarations } = schema::decode(&message.value)?;
    let newer = inner.declare(declarations)?;
    Ok(Message::from(schema::encode(&newer)))
}

/// Keeps the declarations that `inner` stores, as reported by `stored`, those of every other host that
/// the applied one lists ([`keep`]). Each host does the same, so every host ends on the newest that
/// any of them has. Returns once the kernel is dropped.
pub(crate) async fn hand(inner: Weak<Inner>, mut stored: watch::Receiver<Stored>) {
    loop {
        let declarations = stored.borrow_and_update().clone();
        let hosts = declarations.applied().map(|declaration| &declaration.hosts);
        let hosts = hosts.into_iter().flat_map(BTreeMap::keys);
        let kept = hosts.map(|host| keep(&inner, host, declarations.all()));
        let kept = futures::future::join_all(kept);
        let changed = tokio::select! {
            biased;
            changed = stored.changed() => changed,
            _ = kept => stored.changed().await,
        };
        if changed.is_err() {
            return;
        }
    }
}

/// Hands `declarations`, which `inner` stores, to the kernel of `host`, unless that is `inner`, and has
/// `inner` take any newer one that it answers with. Then asks the host to answer once it stores
/// another, and hands them again when it does or the call is cut, as for a host that lost its disk.
/// Waits in between, longer while the host does not answer.
async fn keep(inner: &Weak<Inner>, host: &Name, declarations: Vec<Signed>) {
    let after = declarations
        .last()
        .map(|newest| newest.envelope.digest.clone());
    let handed = schema::encode(&Declare { declarations });
    let another = schema::encode(&Declared { after });
    let mut waits = CALLS.build();
    loop {
        let Some(inner) = inner.upgrade().filter(|inner| !inner.is_stopped()) else {
            return;
        };
        if inner.identity.host() == host {
            return;
        }
        let ask = async |interface, function, values: &Vec<u8>| {
            let kernel = Sender::Component(native::KERNEL);
            let head = inner.head(kernel, native::KERNEL, interface, function);
            let answered = inner.send(head, Some(host), Message::from(values.clone()));
            Ok::<_, Error>(schema::decode::<Vec<Signed>>(&answered.await?.value)?)
        };
        let kept = async {
            inner.declare(ask(Declare::INTERFACE, Declare::FUNCTION, &handed).await?)?;
            ask(Declared::INTERFACE, Declared::FUNCTION, &another).await
        };
        let asked = Instant::now();
        match kept.await {
            Ok(_) => {}
            Err(Error::Reject(why)) => {
                tracing::warn!("`{host}` does not agree with this host on a declaration: {why}");
            }
            Err(Error::Retry(why)) => tracing::debug!("`{host}` is asked again: {why}"),
        }
        drop(inner);
        if asked.elapsed() > LONGEST {
            waits = CALLS.build();
        }
        tokio::time::sleep(waits.next().expect("the waits are without end")).await;
    }
}

/// Publishes on the topic of [`Envelope`], in `database`, the envelope of each declaration that
/// `inner` applies, as reported by `stored`, while its host is the database's. Retries with backoff
/// while that fails. Returns once the kernel is dropped.
pub(crate) async fn publish_declared(
    inner: Weak<Inner>,
    database: Database,
    mut stored: watch::Receiver<Stored>,
) {
    let declared = Topic::<Envelope, _>::from(database);
    let mut waits = WAITS.build();
    loop {
        let applied = {
            let stored = stored.borrow_and_update();
            let Some(inner) = inner.upgrade() else {
                return;
            };
            let database = stored.applied().map(|declaration| &declaration.database);
            let envelope = stored.envelope().cloned();
            envelope.filter(|_| database == Some(inner.identity.host()))
        };
        let mut retry = None;
        if let Some(envelope) = applied {
            let publish = async {
                let newest = declared.newest().await?.and_then(|event| event.value);
                if newest.as_ref() != Some(&envelope) {
                    declared.publish(&envelope).await?;
                }
                Ok::<_, Error>(())
            };
            match publish.await {
                Ok(()) => waits = WAITS.build(),
                Err(error) => {
                    tracing::debug!("failed to publish the declaration: {error}");
                    retry = waits.next();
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
            changed = stored.changed() => if changed.is_err() {
                return;
            },
            () = retried => {}
        }
    }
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
    let mut every = tokio::time::interval_at(Instant::now() + STATUS, STATUS);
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

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::Event as _;
    use schema::database::{Database as _, Put};
    use schema::test::{CLOUD, LOCKET, declaration, root};

    use super::*;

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
