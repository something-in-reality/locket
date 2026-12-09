//! What the tests of a whole locket share: the test's own component, the waits, the components
//! of the tree and their worlds, `log` and `blob` on each host made with its kernel, and the
//! [`Test`] each file builds.

#![allow(dead_code, reason = "each test file uses what it reaches")]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::future::Future;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kernel::Native;
use kernel::test::{Builder, EPOCH, Locket, Paused};
use locket::declaration::{Declaration, Setting, Signed, Use};
use locket::{Event as _, Name, Topic, native};
use log::{Offset, Put};
use manifest::Requirements;
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The test's own component.
pub(crate) const TEST: &str = "test";

/// The test's own component: it reads and publishes the topics the tests assert on, and sends
/// the requests the tests make.
pub(crate) struct Probe;

impl Native for Probe {
    const NAME: &'static str = TEST;
}

/// Awaits `future`, failing past `seconds`.
pub(crate) async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Returns what `attempt` returns once it is `Ok`, trying again for a minute.
pub(crate) async fn until<T, E: Debug, F: Future<Output = Result<T, E>>>(
    mut attempt: impl FnMut() -> F,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        match attempt().await {
            Ok(value) => return value,
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "still failing: {error:?}"
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Returns what `read` returns once `holds` is true of it, reading again for two minutes.
pub(crate) async fn once<T: Debug, F: Future<Output = T>>(
    mut read: impl FnMut() -> F,
    holds: impl Fn(&T) -> bool,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let read = read().await;
        if holds(&read) {
            return read;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never held: {read:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Returns a port of loopback no socket holds now.
pub(crate) fn free() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a free port");
    listener.local_addr().expect("a bound address").port()
}

/// Returns `text` as a name.
pub(crate) fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// Returns `name` as a topic.
pub(crate) fn topic(name: &str) -> Topic {
    name.parse().expect("the contract's topics are topics")
}

/// Returns the topics `uses` names, each with how the test's own component uses it.
pub(crate) fn granted(uses: &[(Topic, &[Use])]) -> BTreeMap<Topic, BTreeSet<Use>> {
    uses.iter()
        .map(|(topic, uses)| (topic.clone(), uses.iter().copied().collect()))
        .collect()
}

/// Returns the directory of the component `name` in the tree's `components/`.
pub(crate) fn source(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../components")
        .join(name)
}

/// Returns the directory of the example `name` in the tree's `examples/`.
pub(crate) fn example(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../examples")
        .join(name)
}

/// Returns the file of the built component `name`, which `nix/gate` builds.
pub(crate) fn wasm(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/wasm32-wasip3/release")
        .join(format!("{}.wasm", name.replace('-', "_")))
}

/// Returns what the `component.toml` in `directory` states.
pub(crate) fn requirements(directory: &Path) -> Requirements {
    let path = directory.join(Requirements::FILE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
    text.parse::<Requirements>()
        .unwrap_or_else(|error| panic!("`{}`: {error}", directory.display()))
}

/// Returns `builder` with the built component `name` on `hosts`, declared with the memory,
/// grants and topics the `component.toml` in `directory` states and the values `settings`, which
/// the settings its grants name are read from.
///
/// # Panics
///
/// Panics where a grant names a setting `settings` lacks or holds no port of.
pub(crate) fn place(
    builder: Builder,
    name: &str,
    directory: &Path,
    hosts: &[&str],
    settings: &[(&str, &str)],
) -> Builder {
    let requirements = requirements(directory);
    let values: BTreeMap<String, String> = settings
        .iter()
        .map(|&(setting, value)| (setting.to_owned(), value.to_owned()))
        .collect();
    let grants = requirements
        .grants(&self::name(name), &values)
        .unwrap_or_else(|error| panic!("`{name}`: {error}"));
    let mut builder = builder;
    for (topic, &keep) in &requirements.topics {
        builder = builder.topic(topic, keep);
    }
    builder
        .component(name, wasm(name), hosts)
        .edit(name, move |component| {
            component.memory = requirements.memory;
            component.grants = grants;
            component.settings = values
                .into_iter()
                .map(|(setting, value)| (setting, Setting::Value(value)))
                .collect();
        })
}

/// Copies the directory `from` to `to`, each link followed.
pub(crate) fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the directory is created");
    for entry in std::fs::read_dir(from).expect("the directory reads") {
        let path = entry.expect("an entry").path();
        let target = to.join(path.file_name().expect("a name"));
        if path.is_dir() {
            copy(&path, &target);
        } else {
            std::fs::copy(&path, &target).expect("the file is copied");
        }
    }
}

/// Returns whether `interface` is of `wasi:cli`, `wasi:clocks` or `wasi:random`, at any version:
/// the kernel serves them to every component with no grant, and Rust's std imports them.
pub(crate) fn served(interface: &str) -> bool {
    ["wasi:cli/", "wasi:clocks/", "wasi:random/"]
        .iter()
        .any(|package| interface.starts_with(package))
}

/// Returns the interfaces the `world.wit` in `directory` imports and exports, but those
/// [`served`] names.
pub(crate) fn stated(directory: &Path) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(directory).expect("the world resolves");
    let world = resolve
        .select_world(&[package], None)
        .expect("the package states one world");
    let world = &resolve.worlds[world];
    let interface = |(key, item): (&WorldKey, &WorldItem)| {
        matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
    };
    let unserved = |interface: &String| !served(interface);
    let imports = world
        .imports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    let exports = world
        .exports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    (imports, exports)
}

/// Asserts that each built component of `components`, by its name and its directory, imports and
/// exports what the `world.wit` in its directory states, but those [`served`] names.
pub(crate) async fn worlds(components: &[(&str, PathBuf)]) {
    let mut builder = Locket::builder().host("host");
    for (name, _) in components {
        builder = builder.component(name, wasm(name), &[]);
    }
    let locket = builder.build().await;
    let unserved = |interfaces: &[String]| -> BTreeSet<String> {
        interfaces
            .iter()
            .filter(|interface| !served(interface))
            .cloned()
            .collect()
    };
    for (name, directory) in components {
        let built = &locket.declaration().components[*name].world;
        let built = (unserved(&built.imports), unserved(&built.exports));
        assert_eq!(
            built,
            stated(directory),
            "`{name}`: the built component, then its world.wit"
        );
    }
}

/// Each host's `log` and `blob`, as the test locket makes them.
#[derive(Debug, Clone)]
pub(crate) struct Natives {
    logs: Arc<Mutex<BTreeMap<String, log::native::Component>>>,
    blobs: Arc<Mutex<BTreeMap<String, blob::Component>>>,
    /// How often each host's collector sweeps.
    collect: Duration,
}

impl Default for Natives {
    fn default() -> Natives {
        Natives::sweeping(blob::COLLECT)
    }
}

impl Natives {
    /// Returns the natives whose collectors sweep each `every`.
    pub(crate) fn sweeping(every: Duration) -> Natives {
        Natives {
            logs: Arc::default(),
            blobs: Arc::default(),
            collect: every,
        }
    }

    /// Returns `builder` with `log` on each of `hosts`, its store under `root`, and `blob` on
    /// every host, its store in memory holding the release.
    pub(crate) fn add(&self, builder: Builder, hosts: &[&str], root: &Path) -> Builder {
        let (logs, blobs, root) = (self.logs.clone(), self.blobs.clone(), root.to_owned());
        let (held, collect) = (self.logs.clone(), self.collect);
        builder
            .handler(hosts, native::log(), move |host, kernel| {
                let log = log::native::Component::new(kernel, root.join(host), now);
                lock(&logs).insert(host.to_owned(), log.clone());
                log
            })
            .blob(move |host, kernel, release| {
                let log = lock(&held)[host].log();
                let (blobs, host) = (blobs.clone(), host.to_owned());
                async move {
                    let (room, clock) = (blob::Room::Memory(u64::MAX), Paused::new(EPOCH));
                    let blob = blob::Component::open(kernel, log, room, clock, collect).await;
                    let blob = blob.expect("the store opens");
                    let released = blob.release(&release).await;
                    released.expect("the release is added");
                    lock(&blobs).insert(host, blob.clone());
                    blob
                }
            })
    }

    /// Returns each host's `log`.
    pub(crate) fn logs(&self) -> BTreeMap<String, log::native::Component> {
        lock(&self.logs).clone()
    }

    /// Returns each host's `blob`.
    pub(crate) fn blobs(&self) -> BTreeMap<String, blob::Component> {
        lock(&self.blobs).clone()
    }
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// Returns the guard of `mutex`, whose state every holder leaves whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A test locket: its kernels, each host's `log` and `blob`, the declaration the hosts were last
/// handed, the stand-ins `S` of what the locket reaches outside it, and the directory its stores
/// are in.
pub(crate) struct Test<S = ()> {
    pub(crate) locket: Locket,
    pub(crate) logs: BTreeMap<String, log::native::Component>,
    pub(crate) blobs: BTreeMap<String, blob::Component>,
    /// The declaration the hosts were last handed.
    pub(crate) declaration: Declaration,
    pub(crate) stand_in: S,
    pub(crate) directory: tempfile::TempDir,
}

impl<S> Test<S> {
    /// Returns the test of `locket`, built with `natives` and its stores in `directory`, with
    /// the stand-ins `stand_in`.
    pub(crate) fn new(
        locket: Locket,
        natives: &Natives,
        directory: tempfile::TempDir,
        stand_in: S,
    ) -> Test<S> {
        Test {
            declaration: locket.declaration().clone(),
            locket,
            logs: natives.logs(),
            blobs: natives.blobs(),
            stand_in,
            directory,
        }
    }

    /// Returns the log, as the first host of the test's own component reaches it.
    pub(crate) fn log(&self) -> log::Log {
        let hosts = &self.declaration.components[TEST].hosts;
        let host = hosts.first().expect("the test's own component is placed");
        self.logs[host.as_str()].log()
    }

    /// Returns the value of the newest event of `key` on `topic`; `None` where it holds none.
    pub(crate) async fn newest(&self, topic: &str, key: &str) -> Option<Vec<u8>> {
        let (log, topic) = (self.log(), self::topic(topic));
        let event = until(|| log.get(TEST, &topic, key)).await;
        event.and_then(|event| event.value)
    }

    /// Returns every event of `topic`, in order.
    pub(crate) async fn events(&self, topic: &str) -> Vec<log::Event> {
        let (log, topic) = (self.log(), self::topic(topic));
        until(|| log.range(TEST, &topic, Offset::from(0), 4096)).await
    }

    /// Appends `value` at `key` of `topic`, as the test's own component.
    pub(crate) async fn put(&self, topic: &str, key: &str, value: Option<Vec<u8>>) {
        let (log, topic) = (self.log(), self::topic(topic));
        let put = || Put {
            topic: topic.clone(),
            key: key.to_owned(),
            value: value.clone(),
            when: None,
        };
        until(|| log.append(TEST, vec![put()])).await;
    }

    /// Hands every host the declaration `edit` makes of the last one, its serial one above.
    pub(crate) fn declare(&mut self, edit: impl FnOnce(&mut Declaration)) {
        edit(&mut self.declaration);
        self.declaration.serial += 1;
        self.locket.declare(&self.declaration);
    }

    /// Returns the declaration the hosts were last handed, signed by the locket's key.
    pub(crate) fn signed(&self) -> Signed {
        self.locket.sign(&self.declaration)
    }

    /// Publishes `signed` on `locket:declaration@1`, as the command does.
    pub(crate) async fn publish(&self, signed: &Signed) {
        self.put(&Signed::TOPIC, "", Some(locket::encode(signed)))
            .await;
    }
}
