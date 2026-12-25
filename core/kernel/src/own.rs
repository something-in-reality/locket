//! What the component `kernel` answers, and the kernel's own work: it keeps every other host at the
//! declarations it stores, and publishes those it applies and its status.

use std::sync::Arc;
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use schema::controller::{Next, Part};
use schema::database::Topic;
use schema::declaration::{Declaration, Envelope, Signed};
use schema::kernel::{Answered, Declare, Declared, Deploy, Ping, Status};
use schema::key::Open;
use schema::{Caller, Error, Hostname, Name, Placement, Request, Result, native};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::database::WAITS;
use crate::inner::Inner;
use crate::instance::LONGEST;
use crate::native::{Called, Native, read};
use crate::refused::Refused;
use crate::signer;
use crate::stored::Stored;
use crate::wire::{Head, Sender};
use crate::{Handle, Message};

/// The interval at which a host's kernel publishes its status while nothing changes. Each is a write to
/// the locket's storage, and a deploy gives up on a host that says nothing for twice as long.
const STATUS: Duration = Duration::from_secs(600);

/// The waits between the calls that keep another host at the newest declaration, or ask it to answer.
/// They stay short, as one that somebody just made knows no other host and starts with what it is handed.
pub(crate) const CALLS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(5))
    .without_max_times();

/// The kernel's own functions, as a component.
pub(crate) struct Own(pub(crate) Handle);

impl Native for Own {
    fn handle(&self, called: Called) -> BoxFuture<'static, Result<Message>> {
        let kernel = self.0.clone();
        async move { answer(&*kernel.running()?, called).await }.boxed()
    }
}

async fn answer(inner: &Inner, called: Called) -> Result<Message> {
    if let Some(Declared { after }) = called.read()? {
        let mut stored = inner.watch_stored();
        // A kernel that stores none has the empty digest.
        let another = |stored: &Stored| {
            let newest = stored.newest().map(|newest| &newest.digest[..]);
            after
                .as_ref()
                .is_none_or(|after| newest.unwrap_or_default() != after)
        };
        let waited = stored.wait_for(another).await;
        let newest = waited.map_err(|_| Refused::Stopped)?.all().pop();
        let current: Vec<Signed> = newest.into_iter().collect();
        return Ok(Message::from(schema::encode(&current)));
    }
    if let Some(Next { after }) = called.read()? {
        return Ok(Message::from(schema::encode(
            &part(inner, &called.caller, after).await?,
        )));
    }
    if let Some(Deploy { envelope, body }) = called.read()? {
        inner.deploy(&called.caller, Signed { envelope, body })?;
        return Ok(Message::from(schema::encode(&())));
    }
    if let Some(Ping) = called.read()? {
        return Ok(Message::from(schema::encode(&())));
    }
    if let Some(Answered) = called.read()? {
        inner.answered().await?;
        return Ok(Message::from(schema::encode(&())));
    }
    if let Some(Open { sealed }) = called.read()? {
        inner.user(&called.caller)?;
        let opened = signer::open(&inner.common.identity, None, sealed).map_err(Refused::Sealed)?;
        return Ok(Message::from(schema::encode(&*opened)));
    }
    declare(inner, called.request, &called.message)
}

/// Returns the part of `caller`, a component of the kernel's own host, of the declaration that the kernel runs, once that
/// is another than that of the digest `after`.
async fn part(inner: &Inner, caller: &Caller, after: Option<Vec<u8>>) -> Result<Part> {
    let component = match caller {
        Caller::Component(Placement { component, host }) if host == inner.host() => component,
        _ => {
            let why = format!("`{caller}` is no component of `{}`", inner.host());
            return Err(Error::Reject(why));
        }
    };
    let mut stored = inner.watch_stored();
    let another = |stored: &Stored| {
        let newest = stored.newest().map(|newest| &newest.digest);
        newest.is_some() && newest != after.as_ref()
    };
    let stored = stored.wait_for(another).await;
    let stored = stored.map_err(|_| Refused::Stopped)?;
    let newest = stored.newest().zip(stored.declaration());
    let (envelope, declaration) = newest.expect("it was waited for");
    Ok(Part {
        digest: envelope.digest.clone(),
        ..declaration.part(component, inner.host())
    })
}

/// Answers a [`Declare`], the one call that a kernel with no declaration takes.
pub(crate) fn declare(inner: &Inner, request: Head, message: &Message) -> Result<Message> {
    let Some(Declare { declarations }) = read(&request, message)? else {
        return Err(Refused::unhandled(request).into());
    };
    let newer = inner.declare(declarations)?;
    Ok(Message::from(schema::encode(&newer)))
}

/// Keeps every other host at the declarations that `kernel` stores. Each host does the same, so all
/// of them end on the newest that any has.
pub(crate) async fn hand(kernel: Handle, mut stored: watch::Receiver<Stored>) {
    loop {
        let declarations = stored.borrow_and_update().clone();
        let declaration = declarations.declaration();
        let hosts = declaration.iter().flat_map(|it| it.hosts.keys());
        let kept = hosts.map(|host| keep(&kernel, host, declarations.all()));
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
async fn keep(kernel: &Handle, host: &Name, declarations: Vec<Signed>) {
    let after = declarations
        .last()
        .map(|newest| newest.envelope.digest.clone());
    let handed = schema::encode(&Declare { declarations });
    let another = schema::encode(&Declared { after });
    if kernel.host() == host {
        return;
    }
    let mut waits = CALLS.build();
    loop {
        let Ok(inner) = kernel.running() else {
            return;
        };
        let ask = async |interface, function, values: &Vec<u8>| {
            let sender = Sender::Component(native::KERNEL);
            let (kernel, values) = ((&native::KERNEL, host), Message::from(values.clone()));
            let answered = inner.send(sender, kernel, &interface, function, values);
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

/// Publishes the status of `kernel`, and the envelope of the declaration that it runs where its host
/// is the database's: at each change, and every [`STATUS`], as the database may since be restored
/// from before them. A change while a status waits for the database takes that one's place.
pub(crate) async fn publish(kernel: Handle) {
    let statuses = Topic::<Status, _>::from(kernel.clone());
    let declared = Topic::<Envelope, _>::from(kernel.clone());
    let Ok(mut addresses) = kernel.running().map(|inner| inner.endpoint.addresses()) else {
        return;
    };
    let mut changed = async || {
        tokio::select! {
            () = kernel.common.changed.notified() => {}
            Ok(()) = addresses.changed() => {}
        }
    };
    let publish = async |status: &Status, envelope: Option<Envelope>| {
        if let Some(envelope) = envelope {
            let newest = declared.newest().await?.and_then(|event| event.value);
            if newest.as_ref() != Some(&envelope) {
                declared.set(&envelope).await?;
            }
        }
        statuses.set(status).await
    };
    let mut published = None;
    let mut due = Instant::now();
    let mut waits = WAITS.build();
    loop {
        let running = kernel.running();
        let Ok((status, envelope)) = running.map(|inner| (inner.status(), deployed(&inner))) else {
            return;
        };
        if published.as_ref() != Some(&status) || due <= Instant::now() {
            let made = tokio::select! {
                biased;
                () = changed() => {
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
            () = changed() => {}
            () = tokio::time::sleep_until(due) => {}
        }
    }
}

/// Returns the envelope of the declaration that `inner` runs, if its host is the database's.
fn deployed(inner: &Inner) -> Option<Envelope> {
    let stored = inner.stored();
    let declaration = stored.declaration()?;
    let envelope = stored.newest();
    envelope
        .filter(|_| declaration.database == *inner.host())
        .cloned()
}

#[cfg(test)]
mod tests {
    use parking_lot::Mutex;
    use schema::Event as _;
    use schema::database::{Append, Next, Page, Position};
    use schema::kernel::State;
    use schema::test::{CLOUD, LOCKET, root};

    use super::*;
    use crate::fixture;

    /// A database that answers while its state is [`State::Running`], and keeps each status.
    struct Storage {
        state: watch::Sender<State>,
        statuses: Arc<Mutex<Vec<Status>>>,
    }

    impl Native for Storage {
        fn handle(&self, called: Called) -> BoxFuture<'static, Result<Message>> {
            let answer = || {
                if *self.state.borrow() != State::Running {
                    return Err(Error::Retry("the log is closed".to_owned()));
                }
                if called.read::<Next>()?.is_some() {
                    return Ok(schema::encode(&Page {
                        events: Vec::new(),
                        next: Position::ZERO,
                        last: true,
                    }));
                }
                let Some(append) = called.read::<Append>()? else {
                    return Err(called.unhandled());
                };
                if append.topic == Status::TOPIC.as_str() {
                    let values = append.puts.iter().filter_map(|put| put.value.as_ref());
                    let statuses = values.map(|value| serde_json::from_slice(value));
                    let statuses = statuses.map(|status| status.expect("a status"));
                    self.statuses.lock().extend(statuses);
                }
                Ok(schema::encode(&Position::ZERO.next()))
            };
            futures::future::ready(answer().map(Message::from)).boxed()
        }

        fn state(&self) -> State {
            self.state.borrow().clone()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_status_that_waits_for_the_database_is_replaced_by_the_newer_one() {
        let directory = tempfile::tempdir().expect("a directory");
        let state = watch::Sender::new(State::Restarting {
            why: "another process has the log".to_owned(),
        });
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
        (kernel.inner)
            .declare(vec![Envelope::seal(&declaration, &root(0).child(&LOCKET))])
            .expect("the declaration applies");
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(statuses.lock().len(), 0);

        state.send_replace(State::Running);
        kernel.inner.handle_of(native::DATABASE).changed();
        tokio::time::sleep(Duration::from_secs(60)).await;
        let statuses = statuses.lock();
        let said = |status: &Status| status.components[&native::DATABASE].state.clone();
        let said: Vec<_> = statuses.iter().map(said).collect();
        assert_eq!(said, [State::Running]);
    }
}
