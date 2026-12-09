//! What the tests of a whole locket share: the test's own component, the waits, the components
//! of the tree and their worlds, and the [`Test`] each file builds.

#![allow(dead_code, reason = "each test file uses what it reaches")]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::future::Future;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::Duration;

use kernel::test::{Builder, Locket};
use log::{Offset, Put};
use manifest::Component;
use schema::declaration::{Declaration, Setting, Signed, Use};
use schema::{Event as _, Name, Placement, Principal, Topic};
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The test's own component.
pub(crate) const TEST: &str = "test";

/// The test's own component: it reads and publishes the topics the tests assert on, and sends
/// the requests the tests make.
pub(crate) struct Probe;

impl runtime::Native for Probe {
    const NAME: &'static str = TEST;
}

/// Awaits `future`, failing past `seconds`.
pub(crate) async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Returns the response of the component `component` of `kernel`, or of the kernel of `host`, to
/// `request`, sent again while it is answered `retry`, as its instance may still be starting, for
/// a minute and a half.
pub(crate) async fn ask<R: schema::native::Request + Clone>(
    kernel: &kernel::Kernel,
    host: Option<&Name>,
    component: &Name,
    request: R,
) -> Result<R::Response, schema::Error> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    loop {
        match kernel.request(host, component, request.clone()).await {
            Err(schema::Error::Retry(_)) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            answered => return answered.map(|response| response.value),
        }
    }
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
pub(crate) fn requirements(directory: &Path) -> Component {
    let path = directory.join(Component::FILE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
    text.parse::<Component>()
        .unwrap_or_else(|error| panic!("`{}`: {error}", directory.display()))
}

/// Returns `builder` with the built component `name` on `hosts`, declared with the memory,
/// grants, topics and settings the `component.toml` in `directory` states, each setting `settings`
/// holds a value of replaced by it; the settings its grants name are read from those.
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
    let mut values: BTreeMap<String, String> = requirements.settings.clone();
    values.extend(
        settings
            .iter()
            .map(|&(setting, value)| (setting.to_owned(), value.to_owned())),
    );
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
    // An interface with no function is types alone: the kernel links it empty, and it is no part
    // of the world.
    let interface = |(key, item): (&WorldKey, &WorldItem)| match item {
        WorldItem::Interface { id, .. } if !resolve.interfaces[*id].functions.is_empty() => {
            Some(resolve.name_world_key(key))
        }
        _ => None,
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

/// A test locket: its kernels, the declaration the hosts were last handed, the stand-ins `S` of
/// what the locket reaches outside it, and a directory of the test's.
pub(crate) struct Test<S = ()> {
    pub(crate) locket: Locket,
    /// The declaration the hosts were last handed.
    pub(crate) declaration: Declaration,
    pub(crate) stand_in: S,
    pub(crate) directory: tempfile::TempDir,
}

impl<S> Test<S> {
    /// Returns the test of `locket`, with `directory` and the stand-ins `stand_in`.
    pub(crate) fn new(locket: Locket, directory: tempfile::TempDir, stand_in: S) -> Test<S> {
        Test {
            declaration: locket.declaration().clone(),
            locket,
            stand_in,
            directory,
        }
    }

    /// Returns the log, as the test's own component reaches it on the first of its hosts.
    pub(crate) fn log(&self) -> log::Log {
        let hosts = &self.declaration.components[TEST].hosts;
        let host = hosts.first().expect("the test's own component is placed");
        let placement = Placement {
            component: name(TEST),
            host: host.clone(),
        };
        self.locket
            .host(host)
            .log()
            .by(Principal::Component(placement))
    }

    /// Returns the value of the newest event of `key` on `topic`; `None` where it holds none.
    pub(crate) async fn newest(&self, topic: &str, key: &str) -> Option<Vec<u8>> {
        let (log, topic) = (self.log(), self::topic(topic));
        let event = until(|| log.get(&topic, key)).await;
        event.and_then(|event| event.value)
    }

    /// Returns every event of `topic`, in order.
    pub(crate) async fn events(&self, topic: &str) -> Vec<log::Event> {
        let (log, topic) = (self.log(), self::topic(topic));
        until(|| log.range(&topic, Offset::from(0), 4096)).await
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
        until(|| log.append(vec![put()])).await;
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
        self.put(&Signed::TOPIC, "", Some(schema::encode(signed)))
            .await;
    }
}
