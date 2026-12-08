//! A whole locket in one process: what its tests share.
//!
//! A test builds a [`Locket`] on tokio's paused clock from a seed, with `log` and `blob` on its
//! first host ([`locket`]), starts it and publishes its declaration ([`start`]), and drives it as
//! its operator. The components are read from `target/wasm32-wasip3/release` ([`wasm`]), where a
//! release build for `wasm32-wasip3` writes them.

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kernel::test::{Builder, Locket};
use kernel::{Handler, Kernel};
use locket::declaration::{Declaration, Hosts, Setting};
use locket::kernel::State;
use locket::mail::Message;
use locket::{Blob, Client as _, Error, Hash, Principal, Result};
use tokio::time::Instant;
use verify::proofs::{Proof, TRANSCRIPT};

/// The longest a test waits for what it expects, in tokio's time.
const PATIENCE: Duration = Duration::from_secs(60 * 60);

/// The wait before a test looks again, in tokio's time.
const AGAIN: Duration = Duration::from_millis(10);

/// The wait before a test sends a request again that was to be retried, in tokio's time.
const RETRY: Duration = Duration::from_millis(100);

/// The address `notifier` sends from.
pub const FROM: &str = "proofs@example.org";

/// The address `notifier` sends to.
pub const TO: &str = "alice@example.org";

/// Returns the path of the WebAssembly of the crate `name`, as a release build for
/// `wasm32-wasip3` writes it.
pub fn wasm(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/wasm32-wasip3/release")
        .join(format!("{}.wasm", name.replace('-', "_")))
}

/// Returns the WebAssembly of the crate `name`.
///
/// # Panics
///
/// Panics where the file does not read.
pub fn read(name: &str) -> Vec<u8> {
    let path = wasm(name);
    std::fs::read(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()))
}

/// Returns the hosts named, as a component's [`Hosts`].
pub fn on(hosts: &[&str]) -> Hosts {
    Hosts::Named(hosts.iter().map(|&host| host.to_owned()).collect())
}

/// Returns the builder of a locket seeded `seed`, of `hosts`, with `log` and `blob` on the first,
/// each with its state.
///
/// # Panics
///
/// Panics where `hosts` is empty.
pub fn locket(seed: u64, hosts: &[&str]) -> Builder {
    let mut builder = Locket::builder().seed(seed);
    for host in hosts {
        builder = builder.host(host);
    }
    let first = on(&hosts[..1]);
    builder
        .component("log", wasm("log"), first.clone())
        .edit("log", |log| log.grants.state = true)
        .component("blob", wasm("blob"), first)
        .edit("blob", |blob| blob.grants.state = true)
}

/// Adds `notifier` on `hosts` to `builder`, sending from [`FROM`] to [`TO`].
pub fn with_notifier(builder: Builder, hosts: &[&str]) -> Builder {
    builder
        .component("notifier", wasm("notifier"), on(hosts))
        .edit("notifier", |component| {
            let settings = [(notifier::FROM, FROM), (notifier::TO, TO)];
            for (name, value) in settings {
                component
                    .settings
                    .insert(name.to_owned(), Setting::Value(value.to_owned()));
            }
        })
}

/// Returns the settings [`with_notifier`] gives `notifier`.
pub fn mail_settings() -> notifier::Settings {
    notifier::Settings {
        from: FROM.to_owned(),
        to: vec![TO.to_owned()],
    }
}

/// Builds the locket, and publishes its declaration as [`publish`] does.
pub async fn start(builder: Builder) -> Locket {
    let locket = builder.build().await;
    let declaration = locket.declaration().clone();
    publish(&locket, &declaration).await;
    locket
}

/// Publishes `declaration` as the operator, once `log` takes it, and waits until each of its
/// hosts applies it; returns its offset.
pub async fn publish(locket: &Locket, declaration: &Declaration) -> u64 {
    let offset = retried("the declaration's publish", || {
        locket.operator().publish(declaration)
    })
    .await;
    for host in declaration.hosts.keys() {
        let kernel = locket.host(host);
        let applied = || (kernel.status().declaration == Some(offset)).then_some(());
        eventually(&format!("`{host}` applies the declaration"), applied).await;
    }
    offset
}

/// Returns the state of the component `name` on `kernel`, where the kernel places it.
pub fn state(kernel: &Kernel, name: &str) -> Option<State> {
    let status = kernel.status();
    let component = status
        .components
        .into_iter()
        .find(|component| component.name == name)?;
    Some(component.state)
}

/// Waits until the component `name` runs on `kernel`.
pub async fn runs(kernel: &Kernel, name: &str) {
    let running = || (state(kernel, name) == Some(State::Running)).then_some(());
    eventually(&format!("`{name}` runs"), running).await;
}

/// Returns what `check` returns once it returns `Some`, calling it again every 10 ms of tokio's
/// time.
///
/// # Panics
///
/// Panics where `check` returns `None` for an hour of tokio's time, naming `what` it waited for.
pub async fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(Instant::now() < deadline, "{what}: not after an hour");
        tokio::time::sleep(AGAIN).await;
    }
}

/// Returns the response to the request `send` sends, sending it again every 100 ms of tokio's
/// time while it gets [`Error::Retry`].
///
/// # Panics
///
/// Panics where the request is rejected, or retried for an hour of tokio's time, naming `what`
/// it sends.
pub async fn retried<T, F, Fut>(what: &str, mut send: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let deadline = Instant::now() + PATIENCE;
    loop {
        match send().await {
            Ok(response) => return response,
            Err(Error::Reject(reason)) => panic!("{what}: rejected: {reason}"),
            Err(Error::Retry(reason)) => {
                assert!(
                    Instant::now() < deadline,
                    "{what}: still retried after an hour: {reason}"
                );
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

/// Returns a proof of `workload` in `steps` steps, asked for by the operator, as the operator
/// publishes it: its transcript is the workload's, which `blob` need not hold.
pub fn proof(workload: &str, steps: u32) -> Proof {
    let transcript = verify::transcript(workload, steps);
    Proof {
        workload: workload.to_owned(),
        steps,
        transcript: Blob {
            hash: Hash::of(&transcript),
            size: transcript.len() as u64,
            media_type: TRANSCRIPT.to_owned(),
        },
        requester: Principal::Operator,
    }
}

/// Returns the host a component's principal names.
///
/// # Panics
///
/// Panics where `principal` is not a component's.
pub fn host_of(principal: &Principal) -> &str {
    match principal {
        Principal::Component(placement) => &placement.host,
        other => panic!("`{other}` is not a component"),
    }
}

/// How a [`Mailbox`] answers a message, given how many times it was sent the same message
/// before.
type Answer = dyn Fn(&Message, usize) -> Result<()> + Send + Sync;

/// A native handler of `locket:mail@1`, which records each message it is sent.
#[derive(Clone)]
pub struct Mailbox {
    sent: Arc<Mutex<Vec<Sent>>>,
    answer: Arc<Answer>,
}

/// A message a [`Mailbox`] was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    /// Who sent it.
    pub principal: Principal,
    /// The message.
    pub message: Message,
    /// When, in tokio's time.
    pub at: Instant,
    /// What the mailbox answered.
    pub result: Result<()>,
}

impl fmt::Debug for Mailbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mailbox")
            .field("sent", &self.sent())
            .finish_non_exhaustive()
    }
}

impl Mailbox {
    /// Returns a mailbox that answers each message with `answer`, given the message and the
    /// number of times it was sent the same message before.
    pub fn new(answer: impl Fn(&Message, usize) -> Result<()> + Send + Sync + 'static) -> Mailbox {
        Mailbox {
            sent: Arc::default(),
            answer: Arc::new(answer),
        }
    }

    /// Returns a mailbox that accepts every message.
    pub fn accepting() -> Mailbox {
        Mailbox::new(|_, _| Ok(()))
    }

    /// Returns each message sent, in the order they arrived.
    pub fn sent(&self) -> Vec<Sent> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Returns each message accepted, in the order they arrived.
    pub fn accepted(&self) -> Vec<Message> {
        let sent = self.sent().into_iter();
        sent.filter(|sent| sent.result.is_ok())
            .map(|sent| sent.message)
            .collect()
    }

    /// Returns the mailbox as the handler of `locket:mail@1`.
    pub fn handler(&self) -> impl Handler {
        let mailbox = self.clone();
        move |principal: Principal, request: Vec<u8>| {
            let result = mailbox.receive(principal, &request);
            async move { result.map(|()| locket::encode(&())) }
        }
    }

    /// Records the message `request` encodes, from `principal`, and returns the answer.
    fn receive(&self, principal: Principal, request: &[u8]) -> Result<()> {
        let message: Message = locket::decode(request)?;
        let mut sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
        let before = sent.iter().filter(|sent| sent.message == message).count();
        let result = (self.answer)(&message, before);
        sent.push(Sent {
            principal,
            message,
            at: Instant::now(),
            result: result.clone(),
        });
        result
    }
}
