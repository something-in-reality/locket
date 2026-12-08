//! A whole locket in one process: what its tests share.
//!
//! A test builds a [`Locket`] on tokio's paused clock from a seed, with `log` on its first host,
//! the store host ([`locket`]), and drives it through native components that send on the imports
//! their worlds state ([`client`]). The components of WebAssembly are read from
//! `target/wasm32-wasip3/release` ([`wasm`]), where a release build for `wasm32-wasip3` writes
//! them.

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kernel::test::{Builder, Locket};
use kernel::{Handler, Kernel, Native};
use locket::declaration::{Line, Setting};
use locket::kernel::State;
use locket::mail::Message;
use locket::{Blob, Client as _, Error, Event, Hash, Import, Interface, Placement, Principal};
use locket::{Result, Schema};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use verify::proofs::{Proof, TRANSCRIPT};
use verify::prover::{Prove, Proved};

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

/// Returns the builder of a locket seeded `seed`, of `hosts`, with `log` and its state on the
/// first: the store host.
///
/// # Panics
///
/// Panics where `hosts` is empty.
pub fn locket(seed: u64, hosts: &[&str]) -> Builder {
    let mut builder = Locket::builder().seed(seed);
    for host in hosts {
        builder = builder.host(host);
    }
    builder
        .component("log", wasm("log"), &hosts[..1])
        .edit("log", |log| log.grants.state = true)
}

/// Adds to `builder` the native component `name` on `hosts`, which sends on `imports`, each a
/// package and an interface, and refuses whatever is sent to it.
pub fn client(
    builder: Builder,
    name: &str,
    hosts: &[&str],
    imports: &[(&str, Interface)],
) -> Builder {
    let refuse = |_: Principal, _: Import, _: Vec<u8>| async {
        Result::<Vec<u8>>::Err(Error::Reject("a test's client handles nothing".into()))
    };
    let mut builder = builder.native(name, hosts, &format!("test:{name}@1"), refuse);
    for &(package, interface) in imports {
        let line = Line {
            package: package.to_owned(),
            interface,
        };
        builder = builder.imports(name, line);
    }
    builder
}

/// Adds `notifier` on `hosts` to `builder`, sending from [`FROM`] to [`TO`].
pub fn with_notifier(builder: Builder, hosts: &[&str]) -> Builder {
    builder
        .component("notifier", wasm("notifier"), hosts)
        .edit("notifier", |component| {
            for (name, value) in [(notifier::FROM, FROM), (notifier::TO, TO)] {
                let setting = Setting::Value(value.to_owned());
                component.settings.insert(name.to_owned(), setting);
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

/// Builds the locket, and waits until every component of every host runs.
pub async fn start(builder: Builder) -> Locket {
    let locket = builder.build().await;
    locket.running().await;
    locket
}

/// Returns the principal of the component `component` on the host `host`.
pub fn at(component: &str, host: &str) -> Principal {
    Principal::Component(Placement {
        component: component.to_owned(),
        host: host.to_owned(),
    })
}

/// Returns the host a component's principal names.
///
/// # Panics
///
/// Panics where `principal` is not a component's.
pub fn host_of(principal: &Principal) -> &str {
    match principal {
        Principal::Component(placement) => &placement.host,
        other => panic!("`{other}` is no component"),
    }
}

/// Returns the proof `prover` publishes of `workload` in `steps` steps, asked for by `requester`.
pub fn proof(workload: &str, steps: u32, requester: Principal) -> Proof {
    let transcript = verify::transcript(workload, steps);
    Proof {
        workload: workload.to_owned(),
        steps,
        transcript: Blob {
            hash: Hash::of(&transcript),
            size: transcript.len() as u64,
            media_type: TRANSCRIPT.to_owned(),
        },
        requester,
    }
}

/// Asks for `workload` to be proved in `steps` steps, as `client`, which imports the `client` of
/// `verify:prover@1`, until the prover answers.
pub async fn prove(client: &Native, workload: &str, steps: u32) -> Proved {
    let request = Prove {
        workload: workload.to_owned(),
        steps,
    };
    retried(&format!("the proof of `{workload}`"), move || {
        client.send(request.clone())
    })
    .await
}

/// Returns the state of the component `name` on `kernel`, where the kernel's declaration places
/// it there.
pub fn state(kernel: &Kernel, name: &str) -> Option<State> {
    kernel.status().components.get(name).cloned()
}

/// Waits until each of `hosts` applies the declaration of serial `serial`.
pub async fn applied(locket: &Locket, hosts: &[&str], serial: u64) {
    for &host in hosts {
        let kernel = locket.host(host);
        let applies = || {
            let declaration = kernel.declaration()?;
            (declaration.serial == serial).then_some(())
        };
        eventually(&format!("`{host}` applies serial {serial}"), applies).await;
    }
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

/// Returns what the future `check` returns resolves to once it is `Some`, calling it again every
/// 10 ms of tokio's time.
///
/// # Panics
///
/// Panics where it resolves to `None` for an hour of tokio's time, naming `what` it waited for.
pub async fn until<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(found) = check().await {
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

/// An event of `test:notes@1`, the topic the tests of `log` write: a text under a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Note {
    /// The name, which is the event's key.
    pub name: String,
    /// The text.
    pub text: String,
}

impl Note {
    /// Returns the note of `text` under `name`.
    pub fn new(name: &str, text: &str) -> Note {
        Note {
            name: name.to_owned(),
            text: text.to_owned(),
        }
    }
}

impl Event for Note {
    const TOPIC: &'static str = "test:notes@1";
    type Key = String;

    fn key(&self) -> String {
        self.name.clone()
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
        move |principal: Principal, _: Import, request: Vec<u8>| {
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
