//! The nix components on the test locket, each test named as the rule it states.
//!
//! `store` is the store host and `other` a second host; `log`, `blob` and the test's own
//! component run on both. `nix-cache` listens on a free port of loopback, and the real `nix` of
//! the dev shell publishes to it and substitutes from it with the arguments `nix-store` states,
//! each nix with its store, configuration and caches in a directory of its own and no substituter
//! but the cache. `nix` runs against the test locket's stand-in program `nix`. Each component is
//! declared with the memory and grants its `component.toml` states; the components are built
//! first, by `nix/gate`, and read from `target/wasm32-wasip3/release`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::future::Future;
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use iroh_blobs::api::proto::BlobStatus;
use kernel::Native;
use kernel::proc::Command;
use kernel::test::{Builder, Locket, Output};
use locket::blob::{COMPONENT, Object};
use locket::declaration::{Declaration, Platform, Setting, Signed, Use, World};
use locket::nix::{Derivation, NAR, Narinfo as Published, Run, State, StorePath};
use locket::{Error, Event as _, Hash, Principal, native};
use log::{Offset, Put, Topic};
use manifest::Requirements;
use nix_store::Cache;
use nix_store::cache::PORT;
use nix_store::proc::nix;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use wit_parser::{Resolve, WorldItem, WorldKey};

/// The store host.
const STORE: &str = "store";

/// The host beside it.
const OTHER: &str = "other";

/// The hosts.
const HOSTS: [&str; 2] = [STORE, OTHER];

/// The test's own component, on every host.
const TEST: &str = "test";

/// The cache's component.
const CACHE: &str = "nix-cache";

/// The builder's component, and the program it runs.
const NIX: &str = "nix";

/// The derivation the builders are told of.
const DRV: &str = "/nix/store/dddddddddddddddddddddddddddddddd-app.drv";

/// The output the stand-in `nix` builds it to.
const OUT: &str = "/nix/store/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-app";

/// The derivations the tests build with the real nix: `c` refers to `b` and `b` to `a`, and
/// `large` is a file of 50 MiB.
const CLOSURE: &str = r#"
let
  link = name: text: derivation {
    inherit name;
    system = builtins.currentSystem;
    builder = "/bin/sh";
    args = [ "-c" "echo ${text} > $out" ];
  };
in rec {
  a = link "a" "a";
  b = link "b" "${a}";
  c = link "c" "${b}";
  large = derivation {
    name = "large";
    system = builtins.currentSystem;
    builder = "/bin/sh";
    args = [ "-c" "s=x; for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do s=$s$s; done; i=0; while [ $i -lt 50 ]; do printf %s $s >> $out; i=$((i+1)); done" ];
  };
}
"#;

/// The test's own component: it reads and publishes the topics the tests assert on.
struct Probe;

impl Native for Probe {
    fn name(&self) -> &str {
        TEST
    }

    fn handle(
        &self,
        _: Principal,
        _: kernel::Message,
    ) -> BoxFuture<'static, locket::Result<kernel::Message>> {
        Box::pin(async { Err(Error::Reject("the test exports nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Returns the topics the test's own component uses, and how.
fn granted() -> BTreeMap<String, BTreeSet<Use>> {
    [
        (Signed::TOPIC, &[Use::Read, Use::Produce][..]),
        (Published::TOPIC, &[Use::Read]),
        (NAR, &[Use::Read, Use::Produce]),
        (Run::TOPIC, &[Use::Read, Use::Produce]),
        (Derivation::TOPIC, &[Use::Produce]),
        (COMPONENT, &[Use::Read]),
    ]
    .into_iter()
    .map(|(topic, uses)| (topic.to_owned(), uses.iter().copied().collect()))
    .collect()
}

/// Returns the directory of the component `name`.
fn source(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../components")
        .join(name)
}

/// Returns the file of the built component `name`.
fn wasm(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/wasm32-wasip3/release")
        .join(format!("{}.wasm", name.replace('-', "_")))
}

/// Returns what the `component.toml` of the component `name` states.
fn requirements(name: &str) -> Requirements {
    let path = source(name).join(Requirements::FILE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
    Requirements::parse(&text).unwrap_or_else(|error| panic!("`{name}`: {error}"))
}

/// Returns a port of loopback no socket holds now.
fn free() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a free port");
    listener.local_addr().expect("a bound address").port()
}

/// Returns the milliseconds since the Unix epoch.
fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// Returns `name` as a topic.
fn named(name: &str) -> Topic {
    name.parse().expect("the contract's topics are topics")
}

/// Returns `arguments` as owned strings.
fn strings(arguments: &[&str]) -> Vec<String> {
    arguments
        .iter()
        .map(|&argument| argument.to_owned())
        .collect()
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// Returns what `attempt` returns once it is `Ok`, trying again for a minute.
async fn until<T, E: Debug, F: Future<Output = Result<T, E>>>(mut attempt: impl FnMut() -> F) -> T {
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

/// Returns what `read` returns once `holds` is true of it, reading again for a minute.
async fn once<T: Debug, F: Future<Output = T>>(
    mut read: impl FnMut() -> F,
    holds: impl Fn(&T) -> bool,
) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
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

/// Returns the status `cache` answers `GET path` with.
async fn asked(cache: Cache, path: &str) -> std::io::Result<u16> {
    let mut stream = tokio::net::TcpStream::connect(cache.address()).await?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nhost: {}\r\nconnection: close\r\n\r\n",
        cache.address()
    );
    stream.write_all(request.as_bytes()).await?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let response = String::from_utf8_lossy(&response);
    let status = response
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok());
    status.ok_or_else(|| std::io::Error::other(format!("no status line: {response}")))
}

/// A test locket running `nix-cache`, `nix` or both, and each host's `log`.
struct Test {
    locket: Locket,
    logs: BTreeMap<String, log::native::Component>,
    /// The declaration the hosts hold.
    declaration: Declaration,
    cache: Cache,
    _directory: tempfile::TempDir,
}

/// Returns the running test locket with `nix-cache` on `caches` and `nix` on `builders`, each as
/// its `component.toml` states with its setting [`PORT`] a free port, and `build` applied to its
/// builder.
async fn built(caches: &[&str], builders: &[&str], build: impl FnOnce(Builder) -> Builder) -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let logs: BTreeMap<String, log::native::Component> = HOSTS
        .iter()
        .map(|&host| {
            let log = log::native::Component::new(host, directory.path().join(host), now);
            (host.to_owned(), log)
        })
        .collect();
    let mut builder = Locket::builder().seed(13);
    for host in HOSTS {
        builder = builder.host(host);
    }
    let (made, held) = (logs.clone(), logs.clone());
    builder = builder
        .stores(&[STORE])
        .native(&HOSTS, native::log(), move |host: &str| made[host].clone())
        .native(&HOSTS, native::blob(), move |host: &str| {
            blob::Component::new(host, held[host].log())
        })
        .native(&HOSTS, World::default(), |_: &str| Probe)
        .edit(TEST, |test| test.grants.topics = granted());
    let port = free();
    for (name, hosts) in [(CACHE, caches), (NIX, builders)] {
        if hosts.is_empty() {
            continue;
        }
        let requirements = requirements(name);
        for (topic, &keep) in &requirements.topics {
            builder = builder.topic(topic, keep);
        }
        builder = builder
            .component(name, wasm(name), hosts)
            .edit(name, move |component| {
                component.memory = requirements.memory;
                component.grants = requirements.grants;
                if !component.grants.sockets.loopback.is_empty() {
                    component.grants.sockets.loopback = vec![port];
                }
                let port = Setting::Value(port.to_string());
                component.settings = BTreeMap::from([(PORT.to_owned(), port)]);
            });
    }
    let locket = build(builder).build().await;
    for host in HOSTS {
        let store = locket.directories(host).root.join("nix/store");
        std::fs::create_dir_all(store).expect("the store directory is created");
    }
    within(60, locket.running()).await;
    let declaration = locket.declaration().clone();
    Test {
        locket,
        logs,
        declaration,
        cache: Cache::new(port),
        _directory: directory,
    }
}

impl Test {
    /// Returns the log of the store host.
    fn log(&self) -> log::Log {
        self.logs[STORE].log()
    }

    /// Returns the value of the newest event of `key` on `topic`; `None` where it holds none.
    async fn newest(&self, topic: &str, key: &str) -> Option<Vec<u8>> {
        let (log, topic) = (self.log(), named(topic));
        let event = until(|| log.get(TEST, &topic, key)).await;
        event.and_then(|event| event.value)
    }

    /// Returns every event of `topic`, in order.
    async fn events(&self, topic: &str) -> Vec<log::Event> {
        let (log, topic) = (self.log(), named(topic));
        until(|| log.range(TEST, &topic, Offset::from(0), 4096)).await
    }

    /// Appends `value` at `key` of `topic`, as the test's own component.
    async fn put(&self, topic: &str, key: Option<&str>, value: Option<Vec<u8>>) {
        let log = self.log();
        let put = || Put {
            topic: named(topic),
            key: key.map(str::to_owned),
            value: value.clone(),
            when: None,
        };
        until(|| log.append(TEST, vec![put()])).await;
    }

    /// Hands every host the declaration, its serial one more, as `edit` changes it.
    fn declare(&mut self, edit: impl FnOnce(&mut Declaration)) {
        self.declaration.serial += 1;
        edit(&mut self.declaration);
        self.locket.declare(&self.declaration);
    }

    /// Publishes the declaration the hosts hold, signed, on `locket:declaration@1`.
    async fn publish(&self) {
        let signed = locket::encode(&self.locket.sign(&self.declaration));
        self.put(Signed::TOPIC, None, Some(signed)).await;
    }

    /// Returns the narinfo of `path` on `locket:narinfo@1`.
    async fn narinfo(&self, path: &StorePath) -> Option<nix_store::Narinfo> {
        let value = self.newest(Published::TOPIC, path.hash_part()).await?;
        let published: Published = locket::decode(&value).expect("a narinfo event");
        Some(published.text.parse().expect("a narinfo"))
    }

    /// Returns the object `name` of `container`.
    async fn object(&self, container: &str, name: &str) -> Option<Object> {
        let value = self.newest(container, name).await?;
        Some(locket::decode(&value).expect("an object event"))
    }

    /// Waits until the cache answers.
    async fn served(&self) {
        let status = until(|| asked(self.cache, "/nix-cache-info")).await;
        assert_eq!(status, 200);
    }

    /// Waits until `component` runs on `to` and no longer on `from`.
    async fn moved(&self, component: &str, from: &str, to: &str) {
        let placed = || {
            let (from, to) = (
                self.locket.host(from).status(),
                self.locket.host(to).status(),
            );
            let running = to.components.get(component) == Some(&locket::kernel::State::Running);
            std::future::ready(running && !from.components.contains_key(component))
        };
        once(placed, |moved| *moved).await;
    }

    /// Publishes [`DRV`] on `locket:derivation@1`.
    async fn derive(&self) {
        let derivation = Derivation {
            path: StorePath(DRV.into()),
            platform: Platform::X86_64Linux,
        };
        self.put(
            Derivation::TOPIC,
            Some(DRV),
            Some(locket::encode(&derivation)),
        )
        .await;
    }

    /// Returns the newest run of [`DRV`].
    async fn run(&self) -> Option<Run> {
        let value = self.newest(Run::TOPIC, DRV).await?;
        Some(locket::decode(&value).expect("a run"))
    }

    /// Returns every run of [`DRV`], in order.
    async fn runs(&self) -> Vec<Run> {
        let events = self.events(Run::TOPIC).await;
        let of = events
            .into_iter()
            .filter(|event| event.key.as_deref() == Some(DRV));
        let decode = |value: Vec<u8>| locket::decode(&value).expect("a run");
        of.filter_map(|event| event.value).map(decode).collect()
    }

    /// Returns whether the store of `host` holds the blob `hash` whole.
    async fn holds(&self, host: &str, hash: Hash) -> bool {
        let store = self.locket.host(host).store().expect("the kernel runs");
        let status = store
            .blobs()
            .status(iroh_blobs::Hash::from_bytes(hash.0))
            .await;
        matches!(status, Ok(BlobStatus::Complete { .. }))
    }
}

/// How a run of the real nix ended.
#[derive(Debug)]
struct Ran {
    success: bool,
    stdout: String,
    stderr: String,
}

/// The real nix: its configuration, caches, store and temporary files in a directory of its own.
#[derive(Debug)]
struct Nix {
    directory: tempfile::TempDir,
}

impl Nix {
    /// Returns a nix with an empty store, and a `nix.conf` that names no substituter.
    fn new() -> Nix {
        let directory = tempfile::tempdir().expect("a directory");
        for name in [
            "conf", "home", "cache", "config", "data", "state", "tmp", "store",
        ] {
            std::fs::create_dir(directory.path().join(name)).expect("a directory");
        }
        std::fs::write(directory.path().join("conf/nix.conf"), "substituters =\n")
            .expect("nix.conf");
        std::fs::write(directory.path().join("closure.nix"), CLOSURE).expect("closure.nix");
        Nix { directory }
    }

    /// Returns the path `name` of its directory.
    fn path(&self, name: &str) -> String {
        self.directory.path().join(name).display().to_string()
    }

    /// Runs `nix` with `arguments` on its store, and prints it and how it ended.
    async fn run(&self, arguments: Vec<String>) -> Ran {
        let mut command = tokio::process::Command::new(NIX);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.path("home"))
            .env("NIX_CONF_DIR", self.path("conf"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("TMPDIR", self.path("tmp"))
            .args(&arguments)
            .args(["--store", &self.path("store")])
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = within(300, command.output()).await.expect("nix runs");
        let ran = Ran {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        println!(
            "$ nix {}\n{}\n{}{}",
            arguments.join(" "),
            output.status,
            ran.stdout,
            ran.stderr
        );
        ran
    }

    /// Builds `attribute` of `closure.nix`, and returns its output's path.
    async fn build(&self, attribute: &str) -> StorePath {
        let file = self.path("closure.nix");
        let arguments = [
            "build",
            "--impure",
            "--no-link",
            "--print-out-paths",
            "--file",
            &file,
        ];
        let ran = self
            .run(
                nix(strings(&arguments)
                    .into_iter()
                    .chain([attribute.to_owned()]))
                .arguments,
            )
            .await;
        assert!(ran.success, "`{attribute}` builds");
        ran.stdout.trim().parse().expect("a store path")
    }

    /// Publishes `paths` to `cache` as the nix components do.
    async fn publish(&self, cache: Cache, paths: &[&StorePath]) -> Ran {
        self.run(nix(cache.publish(paths.iter().copied())).arguments)
            .await
    }

    /// Substitutes `path` from `cache` as the nix components do.
    async fn substitute(&self, cache: Cache, path: &StorePath) -> Ran {
        let mut arguments = strings(&["build", "--no-link"]);
        arguments.extend(cache.substitute());
        arguments.push(path.to_string());
        self.run(nix(arguments).arguments).await
    }

    /// Returns the bytes of the file `path` in its store.
    fn read(&self, path: &StorePath) -> Option<Vec<u8>> {
        std::fs::read(format!("{}{path}", self.path("store"))).ok()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nix_copy_publishes_each_path_as_a_narinfo_event_and_its_nar_as_an_object_of_its_size() {
    let test = built(&[STORE], &[], |builder| builder).await;
    test.served().await;
    let source = Nix::new();
    let (a, b) = (source.build("a").await, source.build("b").await);
    assert!(source.publish(test.cache, &[&b]).await.success);
    for path in [&a, &b] {
        let narinfo = test.narinfo(path).await.expect("a narinfo event");
        assert_eq!(&narinfo.path, path);
        let object = test.object(NAR, &narinfo.nar).await.expect("an object");
        assert_eq!(object.size, narinfo.size);
    }
    let narinfo = test.narinfo(&b).await.expect("the narinfo of `b`");
    assert_eq!(narinfo.references, [a]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_store_substitutes_a_published_path_from_the_cache() {
    let test = built(&[STORE], &[], |builder| builder).await;
    test.served().await;
    let source = Nix::new();
    let b = source.build("b").await;
    assert!(source.publish(test.cache, &[&b]).await.success);
    let empty = Nix::new();
    assert!(empty.substitute(test.cache, &b).await.success);
    assert_eq!(empty.read(&b), source.read(&b));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_the_cache_lacks_is_not_found_and_nix_builds_it_itself() {
    let test = built(&[STORE], &[], |builder| builder).await;
    test.served().await;
    let a = Nix::new().build("a").await;
    let narinfo = format!("/{}.narinfo", a.hash_part());
    assert_eq!(asked(test.cache, &narinfo).await.expect("an answer"), 404);
    let other = Nix::new();
    let file = other.path("closure.nix");
    let mut arguments = strings(&[
        "build",
        "--impure",
        "--no-link",
        "--print-out-paths",
        "--file",
        &file,
        "a",
    ]);
    arguments.extend(test.cache.substitute());
    let ran = other.run(nix(arguments).arguments).await;
    assert!(ran.success);
    assert_eq!(ran.stdout.trim(), a.to_string());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_narinfo_whose_nar_is_missing_fails_the_substitution_with_nix_s_error() {
    let test = built(&[STORE], &[], |builder| builder).await;
    test.served().await;
    let source = Nix::new();
    let b = source.build("b").await;
    assert!(source.publish(test.cache, &[&b]).await.success);
    let narinfo = test.narinfo(&b).await.expect("a narinfo event");
    test.put(NAR, Some(&narinfo.nar), None).await;
    let empty = Nix::new();
    let ran = empty.substitute(test.cache, &b).await;
    assert!(!ran.success);
    assert_eq!(empty.read(&b), None);
    assert!(ran.stderr.contains(&narinfo.nar), "{}", ran.stderr);
}

#[tokio::test(flavor = "multi_thread")]
async fn publishing_a_path_twice_puts_nothing_the_second_time() {
    let test = built(&[STORE], &[], |builder| builder).await;
    test.served().await;
    let source = Nix::new();
    let b = source.build("b").await;
    assert!(source.publish(test.cache, &[&b]).await.success);
    let counted = async || {
        let (narinfos, nars) = (test.events(Published::TOPIC).await, test.events(NAR).await);
        (narinfos.len(), nars.len())
    };
    let first = counted().await;
    assert_eq!(first, (2, 2));
    assert!(source.publish(test.cache, &[&b]).await.success);
    assert_eq!(counted().await, first);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closure_s_narinfos_are_published_after_their_references() {
    let test = built(&[STORE], &[], |builder| builder).await;
    test.served().await;
    let source = Nix::new();
    let c = source.build("c").await;
    let (a, b) = (source.build("a").await, source.build("b").await);
    assert!(source.publish(test.cache, &[&c]).await.success);
    let events = test.events(Published::TOPIC).await;
    let at = |path: &StorePath| -> Vec<Offset> {
        let of = events
            .iter()
            .filter(|event| event.key.as_deref() == Some(path.hash_part()));
        of.map(|event| event.offset).collect()
    };
    let (a, b, c) = (at(&a), at(&b), at(&c));
    assert_eq!((a.len(), b.len(), c.len()), (1, 1, 1), "each path once");
    assert!(a[0] < b[0] && b[0] < c[0], "{a:?} {b:?} {c:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_published_through_the_cache_on_one_host_is_substituted_from_the_cache_on_another() {
    let mut test = built(&[STORE], &[], |builder| builder).await;
    test.served().await;
    let source = Nix::new();
    let b = source.build("b").await;
    assert!(source.publish(test.cache, &[&b]).await.success);
    test.declare(|declaration| {
        let cache = declaration
            .components
            .get_mut(CACHE)
            .expect("the cache is declared");
        cache.hosts = vec![OTHER.into()];
    });
    test.moved(CACHE, STORE, OTHER).await;
    test.served().await;
    let empty = Nix::new();
    assert!(empty.substitute(test.cache, &b).await.success);
    assert_eq!(empty.read(&b), source.read(&b));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_nar_larger_than_nix_cache_s_memory_passes_through_it_both_ways() {
    const MEMORY: u64 = 32 << 20;
    let test = built(&[STORE], &[], |builder| {
        builder.edit(CACHE, |cache| cache.memory = MEMORY)
    })
    .await;
    test.served().await;
    let source = Nix::new();
    let large = source.build("large").await;
    assert!(source.publish(test.cache, &[&large]).await.success);
    let narinfo = test.narinfo(&large).await.expect("a narinfo event");
    assert!(narinfo.size > MEMORY, "{}", narinfo.size);
    let empty = Nix::new();
    assert!(empty.substitute(test.cache, &large).await.success);
    let read = empty.read(&large).expect("the path is substituted");
    assert_eq!(read.len(), 50 << 20);
    assert_eq!(Some(read), source.read(&large));
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_declaration_that_no_longer_reaches_a_path_its_narinfo_and_nar_are_removed_and_one_still_reached_is_kept()
 {
    let mut test = built(&[STORE], &[], |builder| builder).await;
    test.served().await;
    let source = Nix::new();
    let c = source.build("c").await;
    let (a, b) = (source.build("a").await, source.build("b").await);
    assert!(source.publish(test.cache, &[&c]).await.success);
    let nar = test.narinfo(&c).await.expect("the narinfo of `c`").nar;
    test.declare(|declaration| {
        let host = declaration.hosts.get_mut(OTHER).expect("a host");
        host.system = Some(b.clone());
    });
    test.publish().await;
    once(|| test.narinfo(&c), Option::is_none).await;
    once(|| test.object(NAR, &nar), Option::is_none).await;
    for path in [&a, &b] {
        let narinfo = test.narinfo(path).await.expect("a narinfo still reached");
        assert!(test.object(NAR, &narinfo.nar).await.is_some(), "{path}");
    }
    let status = async |path: &StorePath| {
        asked(test.cache, &format!("/{}.narinfo", path.hash_part()))
            .await
            .expect("an answer")
    };
    assert_eq!((status(&b).await, status(&c).await), (200, 404));
}

/// The test locket's stand-in `nix`: it records each command, builds [`DRV`] to [`OUT`] or fails
/// as nix does, and copies.
#[derive(Debug, Clone, Default)]
struct StandIn {
    commands: Arc<Mutex<Vec<Vec<String>>>>,
}

impl StandIn {
    /// Returns the program, which fails each build where `fails`.
    fn program(
        &self,
        fails: bool,
    ) -> impl Fn(Command, Vec<u8>) -> std::future::Ready<Output> + Send + Sync + 'static {
        let commands = Arc::clone(&self.commands);
        move |command: Command, _| {
            let building = command.arguments.iter().any(|argument| argument == "build");
            commands
                .lock()
                .expect("the commands")
                .push(command.arguments);
            let output = match (building, fails) {
                (true, false) => Output {
                    stdout: format!(r#"[{{"drvPath":"{DRV}","outputs":{{"out":"{OUT}"}}}}]"#).into(),
                    stderr: [
                        r#"@nix {"action":"start","id":1,"level":0,"parent":0,"text":"","type":104}"#,
                        r#"@nix {"action":"result","fields":[0,1,1,0],"id":1,"type":105}"#,
                        r#"@nix {"action":"result","fields":[1,1,0,0],"id":1,"type":105}"#,
                        r#"@nix {"action":"stop","id":1}"#,
                    ]
                    .join("\n")
                    .into(),
                    status: 0,
                },
                (true, true) => Output {
                    stdout: Vec::new(),
                    stderr: format!(
                        r#"@nix {{"action":"msg","level":0,"msg":"error: builder for '{DRV}' failed with exit code 1"}}"#
                    )
                    .into(),
                    status: 1,
                },
                (false, _) => Output::default(),
            };
            std::future::ready(output)
        }
    }

    /// Returns how many commands named `subcommand`.
    fn count(&self, subcommand: &str) -> usize {
        let commands = self.commands.lock().expect("the commands");
        let named =
            |arguments: &&Vec<String>| arguments.iter().any(|argument| argument == subcommand);
        commands.iter().filter(named).count()
    }
}

/// Returns whether `run` is the outcome of a build.
fn ended(run: &Option<Run>) -> bool {
    matches!(
        run,
        Some(Run {
            state: State::Built { .. } | State::Failed { .. },
            ..
        })
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn two_builders_told_one_derivation_realise_it_once_and_publish_its_outcome_once() {
    let stand_in = StandIn::default();
    let test = built(&[], &HOSTS, |builder| {
        builder.program(NIX, stand_in.program(false))
    })
    .await;
    test.publish().await;
    test.derive().await;
    let run = once(|| test.run(), ended).await;
    assert!(
        matches!(
            run,
            Some(Run {
                state: State::Built { .. },
                ..
            })
        ),
        "{run:?}"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(stand_in.count("build"), 1);
    let runs = test.runs().await;
    let built = runs
        .iter()
        .filter(|run| matches!(run.state, State::Built { .. }));
    assert_eq!(built.count(), 1, "{runs:?}");
    let builders: BTreeSet<&str> = runs
        .iter()
        .filter_map(|run| match &run.state {
            State::Building { host, .. } => Some(host.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(builders.len(), 1, "{runs:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_derivation_whose_claim_s_builder_is_no_longer_declared_is_taken_over() {
    let stand_in = StandIn::default();
    let test = built(&[], &[STORE], |builder| {
        builder.program(NIX, stand_in.program(false))
    })
    .await;
    test.publish().await;
    let gone = Run {
        derivation: StorePath(DRV.into()),
        state: State::Building {
            host: "gone".into(),
            built: 0,
            line: String::new(),
        },
    };
    test.put(Run::TOPIC, Some(DRV), Some(locket::encode(&gone)))
        .await;
    test.derive().await;
    let run = once(|| test.run(), ended).await;
    assert!(
        matches!(
            run,
            Some(Run {
                state: State::Built { .. },
                ..
            })
        ),
        "{run:?}"
    );
    let runs = test.runs().await;
    assert_eq!(runs.first(), Some(&gone));
    assert!(
        runs.iter()
            .any(|run| matches!(&run.state, State::Building { host, .. } if host == STORE)),
        "{runs:?}"
    );
    assert_eq!(stand_in.count("build"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_that_fails_publishes_failed_with_nix_s_last_lines_and_changes_nothing_else() {
    let stand_in = StandIn::default();
    let test = built(&[], &[STORE], |builder| {
        builder.program(NIX, stand_in.program(true))
    })
    .await;
    test.publish().await;
    test.derive().await;
    let run = once(|| test.run(), ended).await;
    let Some(Run {
        state: State::Failed { host, reason },
        ..
    }) = run
    else {
        panic!("the build fails: {run:?}");
    };
    assert_eq!(host, STORE);
    assert_eq!(
        reason,
        format!("error: builder for '{DRV}' failed with exit code 1")
    );
    assert_eq!(stand_in.count("copy"), 0);
    assert!(test.events(COMPONENT).await.is_empty());
    assert!(test.events(Published::TOPIC).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_built_component_is_an_object_of_locket_component_whose_bytes_are_the_output_s_file() {
    let stand_in = StandIn::default();
    let test = built(&[], &[STORE], |builder| {
        builder.program(NIX, stand_in.program(false))
    })
    .await;
    let bytes = b"\0asm\x0d\0\x01\0 a component".to_vec();
    let name = OUT.trim_start_matches("/nix/store/");
    let directory = test
        .locket
        .directories(STORE)
        .root
        .join("nix/store")
        .join(name);
    std::fs::create_dir_all(&directory).expect("the output's directory is created");
    std::fs::write(directory.join("component.wasm"), &bytes).expect("the file is written");
    test.publish().await;
    test.derive().await;
    let run = once(|| test.run(), ended).await;
    let Some(Run {
        state: State::Built { outputs, component },
        ..
    }) = run
    else {
        panic!("the build succeeds: {run:?}");
    };
    let object = Object {
        hash: Hash::of(&bytes),
        size: bytes.len() as u64,
    };
    assert_eq!(outputs, [StorePath(OUT.into())]);
    assert_eq!(component, Some(object));
    let held = test.object(COMPONENT, &format!("{name}.wasm")).await;
    assert_eq!(held, Some(object));
    assert!(
        test.holds(STORE, object.hash).await,
        "the builder's store holds the blob"
    );
}

/// Returns whether `interface` is of `wasi:cli`, `wasi:clocks` or `wasi:random`, at any version:
/// the kernel serves them to every component with no grant, and Rust's std imports them.
fn served(interface: &str) -> bool {
    ["wasi:cli/", "wasi:clocks/", "wasi:random/"]
        .iter()
        .any(|package| interface.starts_with(package))
}

/// Returns the interfaces `world.wit` of the component `name` imports and exports, but those
/// [`served`] names.
fn stated(name: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(source(name)).expect("the world resolves");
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

#[tokio::test(flavor = "multi_thread")]
async fn each_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    let names = [CACHE, NIX];
    let mut builder = Locket::builder().host(STORE);
    for name in names {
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
    for name in names {
        let built = &locket.declaration().components[name].world;
        let built = (unserved(&built.imports), unserved(&built.exports));
        assert_eq!(
            built,
            stated(name),
            "`{name}`: the built component, then its world.wit"
        );
    }
}
