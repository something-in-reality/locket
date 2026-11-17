//! Two hosts in one process, each with its own blob store, docs store and home directory, on
//! loopback endpoints that find each other through one in-memory address lookup. Each blob store
//! collects every half second, so every test runs under collection.

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use futures_util::StreamExt as _;
use home::{Config, ProtectCallbackHandler, Server};
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointId, RelayMode, SecretKey};
use iroh_blobs::BlobsProtocol;
use iroh_blobs::store::GcConfig;
use iroh_blobs::store::fs::FsStore;
use iroh_blobs::store::fs::options::Options;
use tempfile::TempDir;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

/// The interval the stores collect at.
const COLLECT: Duration = Duration::from_millis(500);

/// The period of the full pass in these tests: longer than [`PATIENCE`], so that every change
/// arrives by the live events or the start's pass.
const RESCAN: Duration = Duration::from_secs(60);

/// The longest a change takes to reach the other host in these tests.
const PATIENCE: Duration = Duration::from_secs(20);

/// The ignore file at a home's root.
const IGNORE: &str = ".belmontignore";

/// A running host's blob store, router and homes' task.
type Running = (FsStore, Router, JoinHandle<()>);

/// One host: its key, its state and home directories, and, while it runs, its blob store, its
/// router and its homes' task.
struct Side {
    name: &'static str,
    seed: u8,
    state: TempDir,
    root: TempDir,
    collect: Duration,
    rescan: Duration,
    excluded: BTreeSet<PathBuf>,
    running: Option<Running>,
}

impl Side {
    /// Returns a host whose home holds an empty `.belmontignore`, which includes every path.
    fn new(name: &'static str, seed: u8) -> Side {
        let side = Side {
            name,
            seed,
            state: tempfile::tempdir().unwrap(),
            root: tempfile::tempdir().unwrap(),
            collect: COLLECT,
            rescan: RESCAN,
            excluded: BTreeSet::new(),
            running: None,
        };
        write(&side.path(IGNORE), "", 0o644);
        side
    }

    fn id(&self) -> EndpointId {
        SecretKey::from_bytes(&[self.seed; 32]).public()
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    fn store(&self) -> &FsStore {
        &self.running.as_ref().expect("a running host").0
    }

    /// Returns the config of this host's home at `root`, in the document of `namespace`, synced
    /// with `peers`.
    fn config(&self, root: &Path, namespace: u8, peers: &[EndpointId]) -> Config {
        Config {
            root: root.to_owned(),
            namespace: Zeroizing::new([namespace; 32]),
            author: Zeroizing::new([self.seed.wrapping_add(100); 32]),
            host: self.name.to_owned(),
            peers: watch::Sender::new(peers.iter().copied().collect()).subscribe(),
            excluded: self.excluded.clone(),
        }
    }

    /// Runs this host's home in the document every test shares, synced with `peer`.
    async fn start(&mut self, peer: EndpointId, lookup: &MemoryLookup) {
        let home = self.config(self.root.path(), 7, &[peer]);
        self.start_homes(lookup, vec![home]).await;
    }

    /// Opens the blob store with the homes' callback, spawns `homes`, mounts blobs and docs, and
    /// runs the homes: the host process's order.
    async fn start_homes(&mut self, lookup: &MemoryLookup, homes: Vec<Config>) {
        let endpoint = endpoint(self.seed, lookup).await;
        let (handler, protect) = ProtectCallbackHandler::new();
        let blobs = self.state.path().join("blobs");
        let mut options = Options::new(&blobs);
        options.gc = Some(GcConfig {
            interval: self.collect,
            add_protected: Some(protect),
        });
        let store = FsStore::load_with_opts(blobs.join("blobs.db"), options)
            .await
            .unwrap();
        let builder = Server::builder(self.state.path().join("home"), handler).rescan(self.rescan);
        let homes = homes
            .into_iter()
            .fold(builder, home::Builder::home)
            .spawn(&endpoint, &store)
            .await
            .unwrap();
        let router = Router::builder(endpoint)
            .accept(iroh_blobs::ALPN, BlobsProtocol::new(&store, None))
            .accept(home::DOCS_ALPN, homes.docs())
            .spawn();
        let name = self.name;
        let task = tokio::spawn(async move {
            if let Err(error) = homes.run().await {
                panic!("the homes of {name} ended: {error}");
            }
        });
        self.running = Some((store, router, task));
    }

    async fn stop(&mut self) {
        if let Some((_, router, task)) = self.running.take() {
            task.abort();
            task.await.ok();
            router.shutdown().await.unwrap();
        }
    }
}

/// Binds an endpoint under the key of `seed` on loopback alone, with relays disabled, finding
/// others through `lookup`, which finds it.
async fn endpoint(seed: u8, lookup: &MemoryLookup) -> Endpoint {
    let endpoint = Endpoint::builder(presets::Minimal)
        .secret_key(SecretKey::from_bytes(&[seed; 32]))
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .address_lookup(lookup.clone())
        .bind()
        .await
        .unwrap();
    lookup.add_endpoint_info(endpoint.addr());
    endpoint
}

async fn pair(a: &mut Side, b: &mut Side) -> MemoryLookup {
    let lookup = MemoryLookup::new();
    a.start(b.id(), &lookup).await;
    b.start(a.id(), &lookup).await;
    lookup
}

/// Waits until `holds` returns true, at most [`PATIENCE`], and returns how long that took.
async fn eventually(what: &str, holds: impl FnMut() -> bool) -> Duration {
    within(PATIENCE, what, holds).await
}

/// Waits until `holds` returns true, at most `patience`, and returns how long that took.
async fn within(patience: Duration, what: &str, mut holds: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !holds() {
        assert!(start.elapsed() < patience, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    start.elapsed()
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

fn write(path: &Path, content: &str, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Writes `content` to `path` with the modification time `seconds` after the epoch.
fn write_at(path: &Path, content: &str, seconds: u64) {
    write(path, content, 0o644);
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

/// Returns the files below `root`, recursively.
fn walk(root: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(root).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            names.extend(walk(&path));
        } else {
            names.push(path.to_string_lossy().into_owned());
        }
    }
    names
}

/// Returns the conflict copies below `root`.
fn conflicts(root: &Path) -> Vec<String> {
    walk(root)
        .into_iter()
        .filter(|name| name.contains(".conflict-"))
        .collect()
}

// A file created on A appears on B with its content and permission bits, and an edit on B
// fast-forwards A, with no conflict copy on either host.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_arrives_with_its_mode_and_an_edit_fast_forwards() {
    let (mut a, mut b) = (Side::new("a", 1), Side::new("b", 2));
    pair(&mut a, &mut b).await;

    write(&a.path("bin/tool"), "#!/bin/sh\necho one\n", 0o755);
    write(&a.path(".ssh/id"), "secret\n", 0o600);
    eventually("bin/tool on b", || {
        read(&b.path("bin/tool")).as_deref() == Some("#!/bin/sh\necho one\n")
    })
    .await;
    assert_eq!(mode(&b.path("bin/tool")), 0o755);
    eventually(".ssh/id on b", || b.path(".ssh/id").exists()).await;
    assert_eq!(mode(&b.path(".ssh/id")), 0o600);

    write(&b.path("bin/tool"), "#!/bin/sh\necho two\n", 0o755);
    eventually("the edit on a", || {
        read(&a.path("bin/tool")).as_deref() == Some("#!/bin/sh\necho two\n")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(mode(&a.path("bin/tool")), 0o755);
    assert_eq!(conflicts(a.root.path()), Vec::<String>::new());
    assert_eq!(conflicts(b.root.path()), Vec::<String>::new());

    a.stop().await;
    b.stop().await;
}

// Thirty-two pairs of hosts start at once, and each host writes a file as it starts: every file
// reaches the other host of its pair by the sync its write schedules, well before the full pass.
#[tokio::test(flavor = "multi_thread")]
async fn files_written_as_hosts_start_arrive_under_load() {
    let pairs = (0..32u8).map(|n| async move {
        let (mut a, mut b) = (Side::new("a", 10 + 2 * n), Side::new("b", 11 + 2 * n));
        pair(&mut a, &mut b).await;
        write(&a.path("from-a"), "a\n", 0o644);
        write(&b.path("from-b"), "b\n", 0o644);
        eventually("a's file on b", || b.path("from-a").exists()).await;
        eventually("b's file on a", || a.path("from-b").exists()).await;
        a.stop().await;
        b.stop().await;
    });
    futures_util::future::join_all(pairs).await;
}

// Three edits on A while B is away reach B as A's latest entry, and B fast-forwards by the
// version vector, with no conflict copy.
#[tokio::test(flavor = "multi_thread")]
async fn edits_while_away_arrive_without_a_conflict() {
    let (mut a, mut b) = (Side::new("a", 1), Side::new("b", 2));
    let lookup = pair(&mut a, &mut b).await;
    write(&a.path("todo"), "0\n", 0o644);
    eventually("todo on b", || {
        read(&b.path("todo")).as_deref() == Some("0\n")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    b.stop().await;
    for n in 1..=3 {
        write(&a.path("todo"), &format!("{n}\n"), 0o644);
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    b.start(a.id(), &lookup).await;

    eventually("the third edit on b", || {
        read(&b.path("todo")).as_deref() == Some("3\n")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(conflicts(a.root.path()), Vec::<String>::new());
    assert_eq!(conflicts(b.root.path()), Vec::<String>::new());

    a.stop().await;
    b.stop().await;
}

// Concurrent edits: the later version takes the path on both hosts, and the host whose version
// lost keeps it beside the path, which reaches the other host.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_edits_leave_a_conflict_copy_on_both() {
    let (mut a, mut b) = (Side::new("a", 1), Side::new("b", 2));
    let lookup = pair(&mut a, &mut b).await;
    write_at(&a.path("notes.md"), "base\n", 1_000);
    eventually("notes.md on b", || {
        read(&b.path("notes.md")).as_deref() == Some("base\n")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    b.stop().await;
    write_at(&a.path("notes.md"), "from a\n", 2_000);
    tokio::time::sleep(Duration::from_millis(500)).await;
    write_at(&b.path("notes.md"), "from b\n", 3_000);
    b.start(a.id(), &lookup).await;

    for side in [&a, &b] {
        eventually("b's version on both", || {
            read(&side.path("notes.md")).as_deref() == Some("from b\n")
        })
        .await;
        eventually("a's version beside it on both", || {
            read(&side.path("notes.md.conflict-a")).as_deref() == Some("from a\n")
        })
        .await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(conflicts(a.root.path()).len(), 1);
    assert_eq!(conflicts(b.root.path()).len(), 1);

    a.stop().await;
    b.stop().await;
}

// A removal on A removes the file on B.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_propagates() {
    let (mut a, mut b) = (Side::new("a", 1), Side::new("b", 2));
    pair(&mut a, &mut b).await;
    write(&a.path("dir/gone.txt"), "soon\n", 0o644);
    eventually("gone.txt on b", || b.path("dir/gone.txt").exists()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    std::fs::remove_file(a.path("dir/gone.txt")).unwrap();
    eventually("the removal on b", || !b.path("dir/gone.txt").exists()).await;

    a.stop().await;
    b.stop().await;
}

// The root ignore file admits only `code` and itself, `code/.gitignore` excludes `target`, hidden
// files and `.git` are included, and an excluded path stays whatever the ignore files say.
#[tokio::test(flavor = "multi_thread")]
async fn ignored_and_excluded_paths_stay() {
    let (mut a, mut b) = (Side::new("a", 1), Side::new("b", 2));
    a.excluded = BTreeSet::from([PathBuf::from("code/secrets")]);
    write(&a.path(IGNORE), "/*\n!/.belmontignore\n!/code\n", 0o644);
    write(&a.path("code/.gitignore"), "target/\n", 0o644);
    write(&a.path("code/target/out.bin"), "built\n", 0o644);
    write(&a.path("code/.git/HEAD"), "ref: refs/heads/main\n", 0o644);
    write(&a.path("code/secrets/token"), "sealed\n", 0o600);
    write(&a.path("notes.txt"), "outside\n", 0o644);
    write(&a.path(".cache/blob"), "cached\n", 0o644);
    std::fs::remove_file(b.path(IGNORE)).unwrap();
    pair(&mut a, &mut b).await;
    write(&a.path("code/src/main.rs"), "fn main() {}\n", 0o644);

    eventually("code/src/main.rs on b", || {
        b.path("code/src/main.rs").exists()
    })
    .await;
    eventually("code/.git/HEAD on b", || b.path("code/.git/HEAD").exists()).await;
    eventually("the ignore file on b", || b.path(IGNORE).exists()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    for stays in [
        "code/target/out.bin",
        "code/secrets/token",
        "notes.txt",
        ".cache/blob",
    ] {
        assert!(!b.path(stays).exists(), "{stays} reached b");
    }

    a.stop().await;
    b.stop().await;
}

// With no `.belmontignore` on either host nothing moves; once A writes one, A's files reach B.
#[tokio::test(flavor = "multi_thread")]
async fn without_an_ignore_file_nothing_moves() {
    let (mut a, mut b) = (Side::new("a", 1), Side::new("b", 2));
    std::fs::remove_file(a.path(IGNORE)).unwrap();
    std::fs::remove_file(b.path(IGNORE)).unwrap();
    write(&a.path("notes.txt"), "here\n", 0o644);
    pair(&mut a, &mut b).await;
    write(&a.path("later.txt"), "here\n", 0o644);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(walk(b.root.path()), Vec::<String>::new());

    write(&a.path(IGNORE), "", 0o644);
    eventually("notes.txt on b", || b.path("notes.txt").exists()).await;
    eventually("later.txt on b", || b.path("later.txt").exists()).await;

    a.stop().await;
    b.stop().await;
}

// The collector keeps each version and the content it names while an entry names it, and takes
// a blob nothing names.
#[tokio::test(flavor = "multi_thread")]
async fn the_collector_keeps_what_entries_name() {
    let (mut a, mut b) = (Side::new("a", 1), Side::new("b", 2));
    pair(&mut a, &mut b).await;
    write(&a.path("kept"), "kept\n", 0o644);
    eventually("kept on b", || b.path("kept").exists()).await;

    let content = iroh_blobs::Hash::new(b"kept\n");
    let stray = b
        .store()
        .add_bytes(&b"stray"[..])
        .temp_tag()
        .await
        .unwrap()
        .hash();
    tokio::time::sleep(COLLECT * 4).await;
    for side in [&a, &b] {
        let held = side.store().blobs().has(content).await.unwrap();
        assert!(held, "{} lost the content", side.name);
    }
    assert!(
        !b.store().blobs().has(stray).await.unwrap(),
        "the stray blob stayed"
    );

    a.stop().await;
    b.stop().await;
}

// A host's two homes each sync with their own peers: A's second home reaches its peer C, and B,
// a peer of A's first home that holds the second home's key, receives none of it, and every
// host refuses a sync of a document it lacks and keeps running.
#[tokio::test(flavor = "multi_thread")]
async fn each_document_syncs_with_its_own_peers() {
    let lookup = MemoryLookup::new();
    let (mut a, mut b, mut c) = (Side::new("a", 1), Side::new("b", 2), Side::new("c", 3));
    let other = tempfile::tempdir().unwrap();
    write(&other.path().join(IGNORE), "", 0o644);
    let homes = vec![
        a.config(a.root.path(), 7, &[b.id()]),
        a.config(other.path(), 8, &[c.id()]),
    ];
    a.start_homes(&lookup, homes).await;
    for side in [&mut b, &mut c] {
        let home = side.config(side.root.path(), 8, &[a.id()]);
        side.start_homes(&lookup, vec![home]).await;
    }

    write(&other.path().join("notes"), "for c\n", 0o644);
    eventually("notes on c", || {
        read(&c.path("notes")).as_deref() == Some("for c\n")
    })
    .await;
    // B's write schedules B's sync with A, which A refuses.
    write(&b.path("from-b"), "for nobody\n", 0o644);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        !b.path("notes").exists(),
        "b received a home it is no peer of"
    );
    for side in [&a, &b, &c] {
        let task = &side.running.as_ref().expect("a running host").2;
        assert!(!task.is_finished(), "the homes of {} ended", side.name);
    }

    a.stop().await;
    b.stop().await;
    c.stop().await;
}

/// Returns the bytes the files below `path` hold, by their allocated blocks.
fn disk_usage(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::read_dir(path)
        .unwrap()
        .flatten()
        .map(|entry| {
            let metadata = entry.metadata().unwrap();
            if metadata.is_dir() {
                disk_usage(&entry.path())
            } else {
                metadata.blocks() * 512
            }
        })
        .sum()
}

/// Returns the number of blobs `store` holds.
async fn blobs(store: &FsStore) -> usize {
    store.blobs().list().stream().await.unwrap().count().await
}

// Imports `FILES` (20,000 by default) files of 512 to 8,191 bytes on A, then syncs them to B,
// and reports the times and the stores' sizes. `RESCAN` sets the full pass's period in seconds,
// whose cost `RUST_LOG=home=debug` reports. Run with `--release --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "measures; run on demand"]
async fn scale() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init()
        .ok();
    let files: usize = std::env::var("FILES").map_or(20_000, |n| n.parse().unwrap());
    let lookup = MemoryLookup::new();
    let (mut a, mut b) = (Side::new("a", 1), Side::new("b", 2));
    let rescan = std::env::var("RESCAN").map_or(3600, |n| n.parse().unwrap());
    for side in [&mut a, &mut b] {
        side.collect = Duration::from_hours(1);
        side.rescan = Duration::from_secs(rescan);
    }
    let mut bytes = 0;
    for n in 0..files {
        let mut content = vec![0; 8192];
        blake3::Hasher::new()
            .update(&n.to_le_bytes())
            .finalize_xof()
            .fill(&mut content);
        let size = 512 + usize::from(u16::from_le_bytes([content[0], content[1]])) % 7680;
        content.truncate(size);
        bytes += size;
        let path = a.path(&format!("d{:03}/f{n:05}", n % 200));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    println!(
        "{files} files, {bytes} bytes, home on disk {} bytes",
        disk_usage(a.root.path())
    );

    // A file's content and its version are two blobs.
    let start = Instant::now();
    a.start(b.id(), &lookup).await;
    while blobs(a.store()).await < 2 * files {
        assert!(
            start.elapsed() < Duration::from_secs(1800),
            "import timed out"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    println!("import on a: {:?}", start.elapsed());

    let start = Instant::now();
    b.start(a.id(), &lookup).await;
    loop {
        let held = walk(b.root.path()).len();
        if held > files {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(1800),
            "sync timed out at {held}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    println!("sync to b: {:?}", start.elapsed());

    // The edits right after the sync wait behind its echoes and acknowledgements, if any queue.
    let settle: u64 = std::env::var("SETTLE").map_or(0, |n| n.parse().unwrap());
    tokio::time::sleep(Duration::from_secs(settle)).await;
    let mut latencies = Vec::new();
    for n in 0..10 {
        let content = format!("edit {n}\n");
        write(&a.path("d000/edited"), &content, 0o644);
        latencies.push(
            within(Duration::from_secs(900), "an edit among the files", || {
                read(&b.path("d000/edited")).as_deref() == Some(content.as_str())
            })
            .await,
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    latencies.sort();
    println!(
        "edit a -> b with {files} files held: median {:?}, max {:?}",
        latencies[latencies.len() / 2],
        latencies[latencies.len() - 1]
    );
    // B restarts: its first full pass finds nothing changed, and an edit on A waits behind it.
    b.stop().await;
    let start = Instant::now();
    b.start(a.id(), &lookup).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    // A pass reconciles its paths in order, so the edit's path sorts after every other.
    write(&a.path("zz/edited"), "after the pass\n", 0o644);
    within(
        Duration::from_secs(900),
        "an edit behind the full pass",
        || read(&b.path("zz/edited")).as_deref() == Some("after the pass\n"),
    )
    .await;
    println!(
        "b's restart, a full pass with nothing changed, then an edit: {:?}",
        start.elapsed()
    );
    for side in [&a, &b] {
        println!(
            "{}: blobs {} bytes, docs {} bytes, home {} bytes",
            side.name,
            disk_usage(&side.state.path().join("blobs")),
            disk_usage(&side.state.path().join("home")),
            disk_usage(side.root.path()),
        );
    }
    a.stop().await;
    b.stop().await;
}

// Measures, twenty times each with the hosts quiet in between, how long a create, an edit and a
// removal on A take to reach B's disk. Run with `--release --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "measures; run on demand"]
async fn latency() {
    let (mut a, mut b) = (Side::new("a", 1), Side::new("b", 2));
    pair(&mut a, &mut b).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (mut created, mut edited, mut removed) = (Vec::new(), Vec::new(), Vec::new());
    for n in 0..20 {
        let path = format!("latency/{n}");
        write(&a.path(&path), "one\n", 0o644);
        created.push(
            eventually("the create", || {
                read(&b.path(&path)).as_deref() == Some("one\n")
            })
            .await,
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        write(&a.path(&path), "two\n", 0o644);
        edited.push(
            eventually("the edit", || {
                read(&b.path(&path)).as_deref() == Some("two\n")
            })
            .await,
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
        std::fs::remove_file(a.path(&path)).unwrap();
        removed.push(eventually("the removal", || !b.path(&path).exists()).await);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    for (what, mut times) in [("create", created), ("edit", edited), ("remove", removed)] {
        times.sort();
        println!(
            "{what} a -> b: min {:?}, median {:?}, max {:?}",
            times[0],
            times[times.len() / 2],
            times[times.len() - 1]
        );
    }
    a.stop().await;
    b.stop().await;
}

// Writes entries with iroh-docs' own `Doc::set_bytes` into a store whose collector runs every
// 50 ms with iroh-docs' protection callback alone, then counts the entries whose value it took.
// iroh-blobs 0.103 lost about 420 of 5,000; the workspace's iroh-blobs must lose none.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "measures; run on demand"]
async fn collector_races_new_entries() {
    use iroh_docs::store::Query;
    use iroh_docs::{Author, Capability, NamespaceSecret};
    let state = tempfile::tempdir().unwrap();
    let lookup = MemoryLookup::new();
    let endpoint = endpoint(1, &lookup).await;
    let (handler, protect) = iroh_docs::engine::ProtectCallbackHandler::new();
    let mut options = Options::new(state.path());
    options.gc = Some(GcConfig {
        interval: Duration::from_millis(50),
        add_protected: Some(protect),
    });
    let store = FsStore::load_with_opts(state.path().join("blobs.db"), options)
        .await
        .unwrap();
    let gossip = iroh_gossip::net::Gossip::builder().spawn(endpoint.clone());
    let docs = iroh_docs::protocol::Docs::persistent(state.path().to_owned())
        .protect_handler(handler)
        .spawn(endpoint.clone(), (*store).clone(), gossip)
        .await
        .unwrap();
    let author = Author::from_bytes(&[101; 32]);
    let id = author.id();
    docs.author_import(author).await.unwrap();
    let secret = NamespaceSecret::from_bytes(&[7; 32]);
    let doc = docs
        .import_namespace(Capability::Write(secret))
        .await
        .unwrap();
    for n in 0..5_000u32 {
        doc.set_bytes(id, format!("k{n}\0"), format!("value {n}"))
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let entries: Vec<_> = doc.get_many(Query::all()).await.unwrap().collect().await;
    let mut lost = 0;
    for entry in &entries {
        let hash = entry.as_ref().unwrap().content_hash();
        if !store.blobs().has(hash).await.unwrap() {
            lost += 1;
        }
    }
    println!(
        "{lost} of {} entries lost their value to the collector",
        entries.len()
    );
    assert_eq!(lost, 0);
    iroh::protocol::ProtocolHandler::shutdown(&docs).await;
    store.shutdown().await.unwrap();
}

// Counts the changes the debounced watcher misses: twenty times, a file is created, edited and
// removed with half a second between, and each step waits for an event on the file's path.
#[test]
#[ignore = "measures; run on demand"]
fn watcher_misses() {
    use notify_debouncer_full::notify::RecursiveMode;
    use notify_debouncer_full::{DebounceEventResult, new_debouncer};
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel::<DebounceEventResult>();
    let mut watcher = new_debouncer(Duration::from_millis(100), None, sender).unwrap();
    watcher.watch(&root, RecursiveMode::Recursive).unwrap();
    let mut missed = Vec::new();
    let mut delays: std::collections::BTreeMap<&str, Vec<Duration>> = Default::default();
    for n in 0..20 {
        let path = root.join(format!("{n}"));
        for what in ["create", "edit", "remove"] {
            while receiver.try_recv().is_ok() {}
            match what {
                "create" => std::fs::write(&path, "one").unwrap(),
                "edit" => std::fs::write(&path, "two").unwrap(),
                _ => std::fs::remove_file(&path).unwrap(),
            }
            let changed = Instant::now();
            let mut seen = false;
            while !seen && changed.elapsed() < Duration::from_secs(2) {
                if let Ok(Ok(events)) = receiver.recv_timeout(Duration::from_millis(5)) {
                    seen = events.iter().any(|event| event.paths.contains(&path));
                }
            }
            if seen {
                delays.entry(what).or_default().push(changed.elapsed());
            } else {
                missed.push(format!("{what} {n}"));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    println!("missed {} of 60 changes: {missed:?}", missed.len());
    for (what, mut delays) in delays {
        delays.sort();
        println!(
            "{what}: the watcher reported after median {:?}, max {:?}",
            delays[delays.len() / 2],
            delays[delays.len() - 1]
        );
    }
}

// Measures the floors under a home's per-file cost: twenty thousand small blobs added to the
// store, then twenty thousand entries set, one at a time and thirty-two at a time.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "measures; run on demand"]
async fn throughput() {
    use iroh_docs::{Author, Capability, NamespaceSecret};
    let state = tempfile::tempdir().unwrap();
    let lookup = MemoryLookup::new();
    let endpoint = endpoint(1, &lookup).await;
    let store = FsStore::load(state.path().join("blobs")).await.unwrap();
    let gossip = iroh_gossip::net::Gossip::builder().spawn(endpoint.clone());
    let docs = iroh_docs::protocol::Docs::persistent(state.path().join("docs"))
        .spawn(endpoint.clone(), (*store).clone(), gossip)
        .await
        .unwrap();
    let author = Author::from_bytes(&[101; 32]);
    let id = author.id();
    docs.author_import(author).await.unwrap();
    let doc = docs
        .import_namespace(Capability::Write(NamespaceSecret::from_bytes(&[7; 32])))
        .await
        .unwrap();

    let start = Instant::now();
    let mut tags = Vec::new();
    for n in 0..20_000u32 {
        let bytes = format!("content {n} {}", "x".repeat(2000));
        tags.push(store.add_bytes(bytes).temp_tag().await.unwrap());
    }
    println!("20000 blobs added one at a time: {:?}", start.elapsed());

    let start = Instant::now();
    for (n, tag) in tags.iter().enumerate().take(10_000) {
        doc.set_hash(id, format!("one/{n}\0"), tag.hash(), 2000)
            .await
            .unwrap();
    }
    println!("10000 entries set one at a time: {:?}", start.elapsed());

    let start = Instant::now();
    futures_util::stream::iter(tags.iter().enumerate().skip(10_000))
        .map(|(n, tag)| {
            let doc = doc.clone();
            async move {
                doc.set_hash(id, format!("many/{n}\0"), tag.hash(), 2000)
                    .await
            }
        })
        .buffer_unordered(32)
        .for_each(|set| async move { set.unwrap() })
        .await;
    println!(
        "10000 entries set thirty-two at a time: {:?}",
        start.elapsed()
    );
    iroh::protocol::ProtocolHandler::shutdown(&docs).await;
    store.shutdown().await.unwrap();
}
