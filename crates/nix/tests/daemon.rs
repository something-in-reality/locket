//! The daemon client against nix's own daemon: `nix daemon --stdio` over a store in a temporary
//! directory for every store operation, and this machine's daemon for a build.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use nix::{
    Building, Daemon, Derivation, Expression, FileSystemObject, NarHash, PathInfo, StorePath,
    System, Tree,
};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

/// A store in a temporary directory, and the daemon serving it over its standard streams.
struct Store {
    daemon: Daemon,
    _dir: TempDir,
}

impl Store {
    /// Returns a new store and a connection to the daemon serving it.
    async fn new() -> Store {
        let dir = tempfile::tempdir().expect("a directory");
        let root = dir.path().canonicalize().expect("the directory's path");
        let daemon = Daemon::spawn(&root).await.expect("the daemon");
        Store { daemon, _dir: dir }
    }
}

/// A file.
fn file(executable: bool, contents: &str) -> FileSystemObject {
    FileSystemObject::Regular {
        executable,
        contents: contents.as_bytes().to_vec(),
    }
}

/// A tree of a file, an executable file in a directory, and a link.
fn tree() -> FileSystemObject {
    FileSystemObject::Directory(BTreeMap::from([
        ("README".into(), file(false, "hello\n")),
        (
            "bin".into(),
            FileSystemObject::Directory(BTreeMap::from([(
                "run.sh".into(),
                file(true, "#!/bin/sh\necho run\n"),
            )])),
        ),
        (
            "link".into(),
            FileSystemObject::Symlink {
                target: "README".into(),
            },
        ),
    ]))
}

/// Copies the path `path_info` describes from `from` to `to`, as its NAR.
async fn copy(from: &mut Daemon, to: &mut Daemon, path_info: &PathInfo) {
    let (nar, sink) = tokio::io::simplex(1024);
    let (sent, added) = tokio::join!(
        from.nar_from_path(path_info, sink),
        to.add_to_store_nar(path_info, nar)
    );
    sent.expect("the NAR");
    added.expect("the path");
}

// A tree lands where `nix store add --name source` of the same directory lands, with the NAR
// hash nix computes.
#[tokio::test]
async fn tree_adds_as_nix_adds_it() {
    let mut store = Store::new().await;
    let tree = Tree::add(&mut store.daemon, &tree())
        .await
        .expect("the tree");
    assert_eq!(
        tree.store_path().to_string(),
        "/nix/store/5gjx1nyv39kwzxwy9hh92vqqkwhrdsnq-source"
    );
    assert_eq!(
        tree.nar_hash().to_string(),
        "sha256-0FeBvBrlNQgGGrehFZpEBCB7yyrODx1BVruDwLERBr4="
    );
    let path_info = store
        .daemon
        .query_path_info(tree.store_path())
        .await
        .expect("the query")
        .expect("a valid path");
    assert_eq!(path_info.nar_size, 888);
    assert!(path_info.references.is_empty());
}

// A path and a path referring to it carry to another store as their NARs, the referred path
// first, and the store records of each what the first store did.
#[tokio::test]
async fn closure_carries_between_stores_referred_paths_first() {
    let (mut from, mut to) = (Store::new().await, Store::new().await);
    let tree = Tree::add(&mut from.daemon, &tree())
        .await
        .expect("the tree");
    let nar = {
        let mut nar = Vec::new();
        let (reader, sink) = tokio::io::simplex(1024);
        let read = async {
            use tokio::io::AsyncReadExt as _;
            let mut reader = reader;
            reader.read_to_end(&mut nar).await.expect("the NAR");
        };
        let path_info = from
            .daemon
            .query_path_info(tree.store_path())
            .await
            .expect("the query")
            .expect("a valid path");
        let (sent, ()) = tokio::join!(from.daemon.nar_from_path(&path_info, sink), read);
        sent.expect("the NAR");
        nar
    };
    let referrer = PathInfo {
        store_path: "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-referrer"
            .parse()
            .expect("a store path"),
        nar_hash: NarHash::from(<[u8; 32]>::from(Sha256::digest(&nar))),
        nar_size: nar.len() as u64,
        references: BTreeSet::from([tree.store_path().clone()]),
        ca: None,
        signatures: BTreeSet::new(),
    };
    from.daemon
        .add_to_store_nar(&referrer, nar.as_slice())
        .await
        .expect("the referrer");

    let closure = referrer
        .store_path
        .closure(&mut from.daemon)
        .await
        .expect("the closure");
    let paths: Vec<&StorePath> = closure.iter().map(|info| &info.store_path).collect();
    assert_eq!(paths, [tree.store_path(), &referrer.store_path]);
    for path_info in &closure {
        copy(&mut from.daemon, &mut to.daemon, path_info).await;
    }
    for path_info in &closure {
        let copied = to
            .daemon
            .query_path_info(&path_info.store_path)
            .await
            .expect("the query");
        assert_eq!(copied.as_ref(), Some(path_info));
    }
}

// A NAR other than the one a path's info describes is refused, and leaves the connection ready.
#[tokio::test]
async fn nar_other_than_described_is_refused() {
    let mut store = Store::new().await;
    let path_info = PathInfo {
        store_path: "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-forged"
            .parse()
            .expect("a store path"),
        nar_hash: NarHash::from([0; 32]),
        nar_size: 8,
        references: BTreeSet::new(),
        ca: None,
        signatures: BTreeSet::new(),
    };
    let refusal = store
        .daemon
        .add_to_store_nar(&path_info, &b"not a nar"[..])
        .await
        .expect_err("a forged NAR");
    assert!(matches!(refusal, nix::Error::Refused { .. }), "{refusal}");
    let absent = store
        .daemon
        .query_path_info(&path_info.store_path)
        .await
        .expect("the query after a refusal");
    assert_eq!(absent, None);
}

/// A source that fails to read: a connection lost.
struct Lost;

impl tokio::io::AsyncRead for Lost {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Err(std::io::ErrorKind::ConnectionReset.into()))
    }
}

// A NAR whose source fails part way leaves its path out of the store and the connection ready:
// the same path then adds from its whole NAR.
#[tokio::test]
async fn nar_whose_source_fails_leaves_the_connection_ready() {
    let mut from = Store::new().await;
    let mut to = Store::new().await;
    let tree = Tree::add(&mut from.daemon, &tree())
        .await
        .expect("the tree");
    let path_info = from
        .daemon
        .query_path_info(tree.store_path())
        .await
        .expect("the query")
        .expect("a valid path");
    let mut nar = Vec::new();
    from.daemon
        .nar_from_path(&path_info, &mut nar)
        .await
        .expect("the NAR");

    let cut = tokio::io::AsyncReadExt::chain(&nar[..nar.len() / 2], Lost);
    let failed = to
        .daemon
        .add_to_store_nar(&path_info, cut)
        .await
        .expect_err("a NAR cut short");
    assert!(matches!(failed, nix::Error::Source(_)), "{failed}");
    let absent = to
        .daemon
        .query_path_info(&path_info.store_path)
        .await
        .expect("the query after a failed source");
    assert_eq!(absent, None);
    to.daemon
        .add_to_store_nar(&path_info, nar.as_slice())
        .await
        .expect("the whole NAR");
    let added = to
        .daemon
        .query_path_info(&path_info.store_path)
        .await
        .expect("the query");
    assert_eq!(added, Some(path_info));
}

/// Evaluates a derivation for this machine, named `name`, whose builder runs `script`.
async fn evaluate(name: &str, script: &str) -> Derivation<System> {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    Expression::new(
        r#"{ name, system, script }: { out = derivation { inherit name system; builder = "/bin/sh"; args = [ "-c" script ]; }; }"#,
    )
    .argstr("name", name)
    .argstr("system", format!("{}-{os}", std::env::consts::ARCH))
    .argstr("script", script)
    .evaluate("out")
    .await
    .expect("the derivation")
}

// A derivation builds through this machine's daemon, its `Builds` progress ending at one built, is
// built from then on, its out-link points at its output, and a builder that fails is a failed
// build with its status.
#[tokio::test]
#[ignore = "needs this machine's nix daemon to build"]
async fn derivation_builds_through_the_daemon() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a time after the epoch")
        .as_nanos();
    let derivation = evaluate("locket-daemon-build", &format!("echo built {nonce} > $out")).await;
    let dir = tempfile::tempdir().expect("a directory");
    let out_link = dir.path().join("result");
    let mut daemon = Daemon::connect(Daemon::SOCKET)
        .await
        .expect("this machine's daemon");
    assert!(!derivation.built(&mut daemon).await.expect("the query"));
    let mut reported = Vec::new();
    let built = derivation
        .build(&mut daemon, &out_link, |building| {
            if let Building::Progress(builds) = building {
                reported.push(builds);
            }
        })
        .await
        .expect("the build");
    let last = reported.last().expect("the builds' progress");
    assert_eq!((last.done, last.failed), (1, 0), "{reported:?}");
    assert!(
        reported.iter().all(|builds| builds.done <= builds.expected),
        "{reported:?}"
    );
    assert_eq!(built.store_path(), derivation.out_path());
    assert_eq!(
        std::fs::read_link(&out_link).expect("the out-link"),
        Path::new(&built.to_string())
    );
    assert!(derivation.built(&mut daemon).await.expect("the query"));
    let contents = std::fs::read_to_string(&out_link).expect("the output");
    assert_eq!(contents, format!("built {nonce}\n"));

    let failing = evaluate("locket-daemon-failure", "exit 1").await;
    let refusal = failing
        .build(&mut daemon, &dir.path().join("failure"), |_| {})
        .await
        .expect_err("a failing builder");
    assert!(
        matches!(&refusal, nix::Error::Build { message }
            if message.contains("permanent-failure") && !message.contains('\u{1b}')),
        "{refusal}"
    );
}
