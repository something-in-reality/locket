//! A locket in memory, with a service that answers from a script.

#![allow(dead_code, reason = "each test uses a part of it")]

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    env, fs, io,
    path::Path,
    process::Command,
    slice,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use bytes::Bytes;
use jiff::Timestamp;
use locket_core::{
    App, AppName, Argument, Author, Batch, Configuration, Declared, Encoded, Encrypted, Event,
    HostName, Key, Log, Position, Record, SecretKey, Signed,
};
use locket_log::{Durable, Ordered, Store, storage};
use locket_runtime::{Outside, Runtime};
use serde::{Deserialize, Serialize};
use tokio::{
    task::yield_now,
    time::{Instant, timeout},
};

/// Declares the Rust types of the events of the test apps.
macro_rules! records {
    ($($name:ident = $type:literal { $($field:ident: $ty:ty),* })*) => {$(
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub(crate) struct $name { $(pub(crate) $field: $ty),* }

        impl Record for $name {
            const TYPE: &'static str = $type;
        }
    )*};
}

records! {
    Order = "order@1" { item: String, quantity: u32 }
    Stock = "stock@1" { quantity: u32 }
    Sale = "sale@1" { item: String, quantity: u32 }
    Receipt = "receipt@1" { status: u16 }
    Comment = "comment@1" { author: String, text: String }
    Note = "note@1" { text: String }
    Count = "count@1" { visits: u32 }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Probe {
    Inputs,
    Notes,
    Panic,
    Endless,
    Send(String),
}

impl Record for Probe {
    const TYPE: &'static str = "command@1";
}

/// The components by their names, built once for each test program.
static COMPONENTS: LazyLock<BTreeMap<&str, Vec<u8>>> = LazyLock::new(|| {
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("apps");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let packages = [
        ("tests/apps", "--examples", "examples", &["sales", "supply", "probe", "counter"][..]),
        ("../../example/alerts", "--lib", "", &["alerts"]),
        ("../../example/comments", "--lib", "", &["comments"]),
    ];
    let mut components = BTreeMap::new();
    for (package, targets, folder, names) in packages {
        let status = Command::new(env!("CARGO"))
            .args(["build", "--release", "--locked", "--target", "wasm32-wasip3", targets])
            .arg("--manifest-path")
            .arg(root.join(package).join("Cargo.toml"))
            .arg("--target-dir")
            .arg(&target)
            .status();
        assert!(status.expect("cargo can be started").success(), "{package} can't be built");
        for name in names {
            let folder = target.join("wasm32-wasip3/release").join(folder);
            let bytes = fs::read(folder.join(format!("{name}.wasm")));
            components.insert(*name, bytes.expect("the component has been built"));
        }
    }
    components
});

pub(crate) fn component(name: &str) -> &'static [u8] {
    &COMPONENTS[name]
}

pub(crate) fn host(name: &str) -> HostName {
    name.parse().expect("a host name")
}

pub(crate) fn app(name: &str) -> AppName {
    name.parse().expect("an app name")
}

pub(crate) fn key(host: &HostName) -> SecretKey {
    locket_core::derive_key(&SecretKey::from_bytes(&[1; 32]), &host.to_string())
}

/// Returns an account at `https://service.example` for `hosts`.
pub(crate) fn account(hosts: &[&str]) -> Argument {
    let token = |name: &&str| (host(name), Encrypted::new(b"token\n", &key(&host(name))));
    let origin = "https://service.example".to_owned();
    Argument::Account { origin, token: hosts.iter().map(token).collect() }
}

/// A locket whose log is in memory.
pub(crate) struct Locket {
    pub(crate) store: Store,
    pub(crate) number: u64,
}

impl Locket {
    pub(crate) async fn new() -> Self {
        let storage = storage("memory:///", None).expect("a storage");
        Self { store: Store::open(storage).await.expect("the log opens"), number: 0 }
    }

    pub(crate) fn log(&self, name: &str) -> Ordered {
        self.store.ordered(Author::Host(host(name)))
    }

    pub(crate) fn runtime<O: Outside>(
        &self,
        name: &str,
        outside: O,
    ) -> Runtime<Ordered, Durable, O> {
        let durable = self.store.durable(Author::Host(host(name)));
        Runtime::new(host(name), key(&host(name)), self.log(name), durable, outside)
            .expect("the runtime starts")
    }

    /// Stores the component `name`, and returns the app with its arguments.
    pub(crate) async fn app<const N: usize>(
        &self,
        name: &str,
        hosts: &[&str],
        arguments: [(&str, Argument); N],
    ) -> App {
        let component = self.log("server").store(component(name)).await.expect("a blob");
        let hosts = hosts.iter().map(|name| host(name)).collect();
        let arguments = arguments.map(|(name, argument)| (name.to_owned(), argument)).into();
        App { hosts, component, arguments }
    }

    /// Publishes a configuration with `apps`, and returns its position.
    pub(crate) async fn deploy(&mut self, apps: &BTreeMap<AppName, App>) -> Position {
        self.number += 1;
        let configuration = Configuration {
            number: self.number,
            hosts: BTreeMap::new(),
            declared: Encoded::new(&Declared { apps: apps.clone(), ..Default::default() }),
            commit: String::new(),
        };
        let signed = Signed::new(&configuration, &SecretKey::from_bytes(&[1; 32]));
        self.publish("", Some(&signed)).await
    }

    pub(crate) async fn publish<T: Record>(&self, id: &str, value: Option<&T>) -> Position {
        let log = self.log("server");
        let mut batch = Batch::after(log.read(&[], None).await.position);
        batch.publish(id, value);
        log.append(batch).await.expect("nobody else publishes the key")
    }

    pub(crate) async fn current<T: Record>(&self, id: &str) -> Option<T> {
        let key = Key::of::<T>(id);
        let page = self.log("server").read(slice::from_ref(&key), None).await;
        let event = page.events.into_iter().find(|event| event.key == key)?;
        event.decode().expect("the value has its shape")
    }

    /// Waits until the key has a value.
    pub(crate) async fn wait<T: Record>(&self, id: &str) -> T {
        let found = async {
            let mut after = None;
            loop {
                if let Some(value) = self.current(id).await {
                    return value;
                }
                let page = self.log("server").read(&[Key::ALL], after).await;
                after = Some(page.position);
            }
        };
        let found = timeout(Duration::from_secs(3600), found).await;
        found.unwrap_or_else(|_| panic!("nothing has published {}/{id}", T::TYPE))
    }

    /// Returns every event of the log.
    pub(crate) async fn events(&self) -> Vec<Event> {
        let log = self.log("server");
        let end = log.read(&[], None).await.position;
        let (mut events, mut after) = (Vec::new(), Position::from(0));
        while after < end {
            let page = log.read(&[Key::ALL], Some(after)).await;
            events.extend(page.events);
            after = page.position;
        }
        events
    }
}

/// A request, and when it was sent.
type Sent = (Instant, http::Request<Bytes>);

/// An outside whose service returns the statuses of a script, and then 200.
#[derive(Clone, Default)]
pub(crate) struct Script {
    pub(crate) statuses: Arc<Mutex<VecDeque<Option<u16>>>>,
    pub(crate) sent: Arc<Mutex<Vec<Sent>>>,
}

impl Script {
    /// `None` is a failed connection.
    pub(crate) fn new(statuses: &[Option<u16>]) -> Self {
        Self { statuses: Arc::new(Mutex::new(statuses.to_vec().into())), sent: Arc::default() }
    }

    pub(crate) fn sent(&self) -> Vec<Sent> {
        self.sent.lock().expect("no panic").clone()
    }
}

impl Outside for Script {
    async fn send(&self, request: http::Request<Bytes>) -> io::Result<http::Response<Bytes>> {
        yield_now().await;
        self.sent.lock().expect("no panic").push((Instant::now(), request));
        let status = self.statuses.lock().expect("no panic").pop_front().unwrap_or(Some(200));
        let status = status.ok_or(io::ErrorKind::ConnectionRefused)?;
        let response = http::Response::builder().status(status).header("x-id", "7");
        Ok(response.body(Bytes::from_static(b"done")).expect("a response"))
    }

    fn now(&self) -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn seed(&self) -> [u8; 32] {
        [7; 32]
    }
}

pub(crate) fn names(apps: &BTreeMap<AppName, App>) -> BTreeSet<AppName> {
    apps.keys().cloned().collect()
}
