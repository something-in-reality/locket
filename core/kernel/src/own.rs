//! What the component `kernel` answers, and the kernel's own work: it keeps every other host at the
//! declarations it stores, and publishes those it applies and its status.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use futures::stream::BoxStream;
use futures::{Stream, StreamExt as _, stream};
use identity::{Format as _, Sealed};
use schema::database::Topic;
use schema::declaration::{Declaration, Envelope, Signed};
use schema::kernel::{Answered, Declare, Declared, Deploy, Ping, Status};
use schema::key::{Open, Seal};
use schema::{Caller, Error, Hostname, Interface, Name, Request, Result, native};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::database::WAITS;
use crate::inner::Inner;
use crate::instance::LONGEST;
use crate::refused::Refused;
use crate::stored::Stored;
use crate::wire::{Head, Sender};
use crate::{Database, Message};

/// The interval at which a host's kernel publishes its status while nothing changes. Each is a write to
/// the locket's storage, and a deploy gives up on a host that says nothing for twice as long.
const STATUS: Duration = Duration::from_secs(600);

/// The waits between the calls that keep another host at the newest declaration. They stay short,
/// as one that somebody just made knows no other host and starts with what it is handed.
const CALLS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(5))
    .without_max_times();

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
    if of(Ping::INTERFACE, Ping::FUNCTION) {
        return Ok(Message::from(schema::encode(&())));
    }
    if of(Answered::INTERFACE, Answered::FUNCTION) {
        inner.answered().await?;
        return Ok(Message::from(schema::encode(&())));
    }
    if of(Seal::INTERFACE, Seal::FUNCTION) {
        let Seal { value } = schema::decode(&message.value)?;
        let sealed = inner.files_key()?.seal(&value);
        return Ok(Message::from(schema::encode(&sealed.encode())));
    }
    if of(Open::INTERFACE, Open::FUNCTION) {
        inner.user(caller)?;
        let Open { sealed } = schema::decode(&message.value)?;
        let key = inner.files_key()?;
        let opened = Sealed::decode(&sealed).and_then(|sealed| key.open(&sealed));
        let opened = opened.map_err(Refused::File)?;
        return Ok(Message::from(schema::encode(&*opened)));
    }
    handed(inner, request, &message)
}

/// Handles a [`Declare`], which a kernel with no declaration takes from anyone.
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

/// Keeps every other host at the declarations that `inner` stores. Each host does the same, so all
/// of them end on the newest that any has.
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

/// Hands `declarations` to the kernel of `host`, and takes any newer one that it answers with. Then
/// asks the host to answer once it stores another, and hands them again when it does or the call is
/// cut, as for a host that lost its disk.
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
            let answered = inner.send(head, host, Message::from(values.clone()));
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

/// Has `endpoint` use the relay of each declaration that the kernel runs.
pub(crate) async fn relay(
    endpoint: net::Endpoint,
    mut declared: watch::Receiver<Option<Arc<Declaration>>>,
) {
    loop {
        let relay = (declared.borrow_and_update().as_ref())
            .map(|declaration| declaration.relay.as_ref().map(Hostname::relay));
        if let Some(relay) = relay {
            endpoint.relay(relay).await;
        }
        if declared.changed().await.is_err() {
            return;
        }
    }
}

/// Publishes the status of `inner`, and the envelope of the declaration that it runs where its host
/// is the database's: at each change, and every [`STATUS`], as the database may since be restored
/// from before them. A change while a status waits for the database takes that one's place.
pub(crate) async fn publish(inner: Weak<Inner>, database: Database) {
    let statuses = Topic::<Status, _>::from(database.clone());
    let declared = Topic::<Envelope, _>::from(database);
    let Some(mut changes) = inner.upgrade().map(|inner| changes(&inner)) else {
        return;
    };
    let publish = async |status: &Status, envelope: Option<Envelope>| {
        if let Some(envelope) = envelope {
            let newest = declared.newest().await?.and_then(|event| event.value);
            if newest.as_ref() != Some(&envelope) {
                declared.publish(&envelope).await?;
            }
        }
        statuses.set(status).await
    };
    let mut published = None;
    let mut due = Instant::now();
    let mut waits = WAITS.build();
    loop {
        let running = inner.upgrade().filter(|inner| !inner.is_stopped());
        let Some((status, envelope)) = running.map(|inner| (inner.status(), deployed(&inner)))
        else {
            return;
        };
        if published.as_ref() != Some(&status) || due <= Instant::now() {
            let made = tokio::select! {
                biased;
                Some(()) = changes.next() => {
                    published = None;
                    continue;
                }
                made = publish(&status, envelope) => made,
            };
            let wait = match made {
                Ok(_) => {
                    published = Some(status);
                    waits = WAITS.build();
                    STATUS
                }
                Err(error) => {
                    tracing::debug!("failed to publish the status: {error}");
                    published = None;
                    waits.next().expect("the waits are without end")
                }
            };
            due = Instant::now() + wait;
        }
        tokio::select! {
            biased;
            Some(()) = changes.next() => {}
            () = tokio::time::sleep_until(due) => {}
        }
    }
}

/// Returns the envelope of the declaration that `inner` runs, if its host is the database's.
fn deployed(inner: &Inner) -> Option<Envelope> {
    let stored = inner.stored();
    let database = &stored.applied()?.database;
    let envelope = stored
        .envelope()
        .filter(|_| database == inner.identity.host());
    envelope.cloned()
}

/// Returns a stream of the times at which the status of `inner` may be another.
fn changes(inner: &Inner) -> impl Stream<Item = ()> + use<> {
    let changed = stream::unfold(inner.changed.clone(), async |changed| {
        changed.notified().await;
        Some(((), changed))
    });
    let addresses = updates(inner.endpoint.addresses());
    let natives = inner.natives.values().map(|native| updates(native.state()));
    stream::select_all(natives.chain([changed.boxed(), addresses]))
}

/// Returns a stream of the times at which `watched` changes.
fn updates<T: Send + Sync + 'static>(watched: watch::Receiver<T>) -> BoxStream<'static, ()> {
    let updates = stream::unfold(watched, async |mut watched| {
        watched.changed().await.ok()?;
        Some(((), watched))
    });
    updates.boxed()
}

#[cfg(test)]
mod tests {
    use futures::FutureExt as _;
    use futures::future::BoxFuture;
    use parking_lot::Mutex;
    use schema::Event as _;
    use schema::database::{Append, Next, Page, Position};
    use schema::kernel::State;
    use schema::test::{CLOUD, LOCKET, root};

    use super::*;
    use crate::{Native, fixture};

    /// A database that answers while its state is [`State::Running`], and keeps each status.
    struct Storage {
        state: watch::Sender<State>,
        statuses: Arc<Mutex<Vec<Status>>>,
    }

    impl Native for Storage {
        fn handle(
            &self,
            _: Caller,
            _: &Interface,
            function: &str,
            message: Message,
        ) -> BoxFuture<'static, Result<Message>> {
            let answer = || {
                if *self.state.borrow() != State::Running {
                    return Err(Error::Retry("the log is closed".to_owned()));
                }
                if function == Next::FUNCTION {
                    return Ok(schema::encode(&Page {
                        events: Vec::new(),
                        next: Position::ZERO,
                        last: true,
                    }));
                }
                let append: Append = schema::decode(&message.value)?;
                if append.topic == Status::TOPIC.as_str() {
                    let values = append.puts.iter().filter_map(|put| put.value.as_ref());
                    let statuses = values.map(|value| schema::decode(value));
                    let mut kept = self.statuses.lock();
                    kept.extend(statuses.collect::<std::result::Result<Vec<_>, _>>()?);
                }
                Ok(schema::encode(&Position::ZERO.next()))
            };
            futures::future::ready(answer().map(Message::from)).boxed()
        }

        fn state(&self) -> watch::Receiver<State> {
            self.state.subscribe()
        }

        fn close(&self) -> BoxFuture<'static, ()> {
            futures::future::ready(()).boxed()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_status_that_waits_for_the_database_is_replaced_by_the_newer_one() {
        let directory = tempfile::tempdir().expect("a directory");
        let state = watch::Sender::new(State::Restarting("another process has the log".to_owned()));
        let statuses = Arc::default();
        let storage = Storage {
            state: state.clone(),
            statuses: Arc::clone(&statuses),
        };
        let network = net::Network::new(0);
        let builder = fixture::host(&network, directory.path(), CLOUD);
        let kernel = builder.native(native::DATABASE, |_| storage).start().await;
        let kernel = kernel.expect("the kernel starts");
        let declaration = Declaration::default();
        kernel
            .declare(Envelope::seal(&declaration, &root(0).child(&LOCKET)))
            .expect("the declaration applies");
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(statuses.lock().len(), 0);

        state.send_replace(State::Running);
        tokio::time::sleep(Duration::from_secs(60)).await;
        let statuses = statuses.lock();
        let said = |status: &Status| status.components[&native::DATABASE].state.clone();
        let said: Vec<_> = statuses.iter().map(said).collect();
        assert_eq!(said, [State::Running]);
    }
}
