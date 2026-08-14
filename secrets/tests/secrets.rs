//! The crate against the lock's fixture: the real authoring pipeline, end to
//! end. The fixture's `.secret` files are real intake blobs sealed to the
//! root-derived intake key; the suite opens them, rewraps for each audience,
//! and holds the committed lock's sealed tables and the committed per-host
//! blobs to what the pipeline produces. The seal is deterministic, so the
//! committed bytes are reproducible from the fixture seed and the tree alone.
//! `BLESS=1` re-authors `cluster.lock` and the committed blobs after an
//! intentional change; the specs stay the lock suite's to bless.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;

use identity::{Name, Seed};
use lock::{Belmont, Cluster, Lock, Nixpkgs, Pins, Resolutions};
use secrets::Blob;

/// The root of trust the fixture is minted from — the lock suite's own.
fn seed() -> Seed<identity::Root> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("seed.key");
    fs::write(&path, "07".repeat(32)).expect("writing the seed");
    Seed::<identity::Root>::load(&path).expect("loading the seed")
}

/// The pins the lock suite authors under — fixed, so the committed lock moves
/// when the tree moves and never otherwise.
fn pins() -> Pins {
    Pins {
        belmont: Belmont {
            version: "0.6.0".into(),
            rev: "0000000000000000000000000000000000000000".into(),
        },
        nixpkgs: Nixpkgs {
            rev: "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".into(),
            hash: "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=".into(),
        },
    }
}

/// The lock crate's committed fixture, reached in place: the fixture and its
/// documents live with the lock suite.
fn fixture() -> Cluster {
    let dir: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "..",
        "lock",
        "tests",
        "fixture",
        "clusters",
        "dev",
    ]
    .iter()
    .collect();
    Cluster::open(&dir).expect("the cluster")
}

/// Every `.secret` intake the tree holds, opened with the root-derived intake
/// key and rewrapped for the hosts the declaration places it on — the reading
/// the authoring verb takes, before a lock exists to state it.
fn rewrapped(cluster: &Cluster) -> BTreeMap<String, BTreeMap<Name, Blob>> {
    let root = seed();
    let cluster_seed = root.child(cluster.name());
    walkdir::WalkDir::new(cluster.repo())
        .into_iter()
        .map(|entry| entry.expect("walking the repo").into_path())
        .filter(|path| path.extension() == Some(OsStr::new(lock::SECRET)))
        .map(|path| {
            let src = path
                .strip_prefix(cluster.repo())
                .expect("walked under the repo")
                .to_string_lossy()
                .into_owned();
            let audience = cluster.audience(&src).expect("the audience");
            let intake = fs::read(&path).expect("the intake");
            let plaintext = secrets::open(&root.secret_key(), src.as_bytes(), &intake)
                .expect("the intake opens with the root-derived key");
            let blobs = secrets::rewrap(&cluster_seed, &src, &audience, &plaintext);
            (src, blobs)
        })
        .collect()
}

/// Author the fixture's lock through the real pipeline: cards from the seed,
/// sealed tables from the rewrap.
fn author(cluster: &Cluster) -> Lock {
    let sealed = rewrapped(cluster)
        .into_iter()
        .map(|(src, blobs)| {
            (
                src,
                blobs
                    .into_iter()
                    .map(|(host, blob)| (host, blob.hash()))
                    .collect(),
            )
        })
        .collect();
    let resolutions = Resolutions::derive(&seed().child(cluster.name()), cluster, pins(), sealed)
        .expect("the resolutions");
    Lock::build(cluster, resolutions).expect("build")
}

/// The committed sealed tables and blobs are what the pipeline produces: open
/// the intake with the root key, rewrap for the audience, compare hashes with
/// the committed lock, and hold each committed blob to its bytes. `BLESS=1`
/// re-authors the lock and the blobs — the one mechanism that moves them.
#[test]
fn the_committed_seals_are_the_pipelines() {
    let cluster = fixture();
    let lock = author(&cluster);

    if std::env::var_os("BLESS").is_some() {
        fs::write(cluster.lock_path(), lock.to_string()).expect("blessing the lock");
        for blobs in rewrapped(&cluster).values() {
            for blob in blobs.values() {
                let path = cluster.secret_path(blob.hash());
                fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
                fs::write(&path, blob.as_bytes()).expect("blessing a blob");
            }
        }
    }

    let committed = Lock::parse(&fs::read_to_string(cluster.lock_path()).expect("the lock"))
        .expect("the committed lock parses");
    assert_eq!(
        committed.resolutions().sealed,
        lock.resolutions().sealed,
        "the committed sealed tables are the rewrap's — BLESS=1 re-authors them after an \
         intentional change"
    );
    for (src, blobs) in rewrapped(&cluster) {
        for (host, blob) in blobs {
            let bytes = fs::read(cluster.secret_path(blob.hash()))
                .unwrap_or_else(|e| panic!("{src} for {host}: reading the committed blob: {e}"));
            assert_eq!(bytes, blob.as_bytes(), "{src} for {host}");
        }
    }
    assert_eq!(Lock::verify(&cluster).expect("verify"), committed);
}

/// A sealed file's audience is its placement: the hosts whose selections
/// carry it, derived by the walk — and `Cluster::audience`, the declaration
/// reading a seal is written against, agrees with the lock's own for every
/// secret the fixture carries.
#[test]
fn a_secrets_audience_is_its_placement() {
    let cluster = fixture();
    let lock = author(&cluster);
    let audience = |src: &str| -> Vec<String> {
        lock.secrets()
            .iter()
            .find(|s| s.src == src)
            .unwrap_or_else(|| panic!("the lock names no secret {src}"))
            .audience
            .iter()
            .map(Name::to_string)
            .collect()
    };
    assert_eq!(
        audience("settings/tuning/root/var/lib/secrets/token.secret"),
        ["dev-3", "local-server"]
    );
    assert_eq!(
        audience("users/dyl/home/.config/git/credentials.secret"),
        ["dev-3"],
        "a home placement lands only where a user carries it"
    );

    assert!(!lock.secrets().is_empty(), "the fixture carries secrets");
    for secret in lock.secrets() {
        assert_eq!(
            cluster.audience(&secret.src).expect("the audience"),
            secret.audience.iter().cloned().collect::<BTreeSet<_>>(),
            "{}: the two pipelines share the rule",
            secret.src
        );
    }
}

/// The sealed table is the rewrap's, and it covers the audience exactly: a
/// blob per host that carries the file, opening with that host's seed alone.
/// A table that names a host outside the audience and one that leaves a host
/// of it unsealed are both refused.
#[test]
fn the_sealed_table_covers_its_audience_exactly() {
    let cluster = fixture();
    let lock = author(&cluster);
    let root = seed();
    let seed = root.child(cluster.name());
    for secret in lock.secrets() {
        assert!(
            secret.sealed.keys().eq(&secret.audience),
            "{} seals {:?} for an audience of {:?}",
            secret.src,
            secret.sealed.keys().collect::<Vec<_>>(),
            secret.audience
        );
    }

    // The blobs the recorded addresses stand for: rewrapped from the tree,
    // each opening with the seed of the host it was sealed for and no other.
    let src = "users/dyl/home/.config/git/credentials.secret";
    let intake = fs::read(cluster.repo().join(src)).expect("the intake");
    let plaintext =
        secrets::open(&root.secret_key(), src.as_bytes(), &intake).expect("the intake opens");
    let audience = cluster.audience(src).expect("the audience");
    for (host, blob) in secrets::rewrap(&seed, src, &audience, &plaintext) {
        assert_eq!(
            *secrets::open(
                &seed.child(&host).secret_key(),
                src.as_bytes(),
                blob.as_bytes()
            )
            .expect("the blob"),
            *plaintext
        );
        assert!(secrets::open(&seed.secret_key(), src.as_bytes(), blob.as_bytes()).is_err());
    }

    let rendered = lock.to_string();
    let line = rendered
        .lines()
        .find(|line| line.starts_with("sealed") && !line.contains("local-server"))
        .expect("the seal of the file one host carries");
    let hash = format!("blake3-{}", "ab".repeat(32));
    for (context, patched) in [
        (
            "a host of the audience left unsealed",
            "sealed   = {}".into(),
        ),
        (
            "a seal outside the audience",
            format!("sealed   = {{ local-server = \"{hash}\" }}"),
        ),
    ] {
        let err = format!(
            "{:#}",
            Lock::parse(&rendered.replace(line, &patched)).expect_err(context)
        );
        assert!(
            err.contains("covers its audience exactly"),
            "{context}: {err}"
        );
    }
}

/// A lock that names a blob nowhere committed refuses to verify: presence is
/// the check, because opening needs a seed and verify has none by design.
#[test]
fn a_lock_naming_an_absent_blob_refuses_to_verify() {
    let repo = tempfile::tempdir().expect("tempdir");
    for entry in walkdir::WalkDir::new(fixture().repo()) {
        let entry = entry.expect("walking the fixture");
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(fixture().repo())
            .expect("walked under the fixture");
        let path = repo.path().join(rel);
        fs::create_dir_all(path.parent().expect("a directory")).expect("creating fixture dirs");
        fs::copy(entry.path(), &path).expect("copying a fixture file");
    }
    let cluster = Cluster::open(&repo.path().join("clusters/dev")).expect("the cluster");
    let committed = author(&cluster);
    let missing = committed.secrets()[0]
        .sealed
        .values()
        .next()
        .expect("a seal");
    fs::remove_file(cluster.secret_path(*missing)).expect("removing the blob");

    let err = format!("{:#}", Lock::verify(&cluster).expect_err("verify refuses"));
    assert!(err.contains("no blob is committed"), "{err}");
    assert!(err.contains("commit the blob"), "{err}");
}
