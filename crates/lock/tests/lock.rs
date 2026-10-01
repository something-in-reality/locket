//! The crate against a real tree, through its public surface. `tests/fixture/` is a data
//! repository whose intakes, `cluster.lock` and sealed copies are what authoring writes under the
//! known-answer root, and `tests/input/<host>.json` is each host's input. `BLESS=1` re-authors
//! both.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use identity::{Name, ReadKey, Root, Sealed, Seed};
use lock::{Declaration, Error, Manifest, Nixpkgs, ObjectId, Repositories, Repository};

/// The known-answer root: the bytes 0 to 31, as identity's vectors use it.
const ROOT: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

/// The fixture's intakes and their plaintexts.
const INTAKES: [(&str, &[u8]); 2] = [
    (
        "settings/tuning/root/var/lib/secrets/token.secret",
        b"a token for every host\n",
    ),
    (
        "users/dyl/home/.config/git/credentials.secret",
        b"https://dyl:hunter2@github.com\n",
    ),
];

/// The belmont revision the fixture's lock pins: `main` at cycle 1a.
const BELMONT: &str = "8d70653a2305f76bba65abd233e9fd2c9d0a5519";

fn tests() -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests"].iter().collect()
}

fn fixture() -> PathBuf {
    tests().join("fixture")
}

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

fn known_root() -> Seed<Root> {
    let dir = tempfile::tempdir().expect("a directory");
    let path = dir.path().join("root.seed");
    fs::write(&path, ROOT).expect("the root seed file");
    Seed::load(&path).expect("the known-answer root")
}

fn belmont() -> ObjectId {
    BELMONT.parse().expect("an object id")
}

fn nixpkgs() -> Nixpkgs {
    Nixpkgs {
        branch: "nixos-unstable".into(),
        revision: "e4bae1bd10c9c57b2cf517953ab70060a828ee6f"
            .parse()
            .expect("an object id"),
        hash: "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc="
            .parse()
            .expect("a NAR hash"),
    }
}

// A refusal and its causes, as `tracing` renders one.
fn chain(error: &dyn std::error::Error) -> String {
    std::iter::successors(Some(error), |e| e.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

/// Copies every file below `from` into `to` that `keep` accepts, by repository-relative path.
fn copy(from: &Path, to: &Path, keep: impl Fn(&Path) -> bool) {
    for entry in walkdir(from) {
        let relative = entry.strip_prefix(from).expect("below the root");
        if keep(relative) {
            let target = to.join(relative);
            fs::create_dir_all(target.parent().expect("a directory")).expect("directories");
            fs::copy(&entry, &target).expect("a copy");
        }
    }
}

/// Returns every file below `root`, sorted, skipping `.git`.
fn walkdir(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("a directory") {
            let path = entry.expect("an entry").path();
            if path.file_name().is_some_and(|name| name == ".git") {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Whether a repository-relative path is something authoring writes.
fn authored(relative: &Path) -> bool {
    let text = relative.to_string_lossy();
    text.ends_with(".secret")
        || text == "clusters/dev/cluster.lock"
        || text.starts_with("clusters/dev/secrets/")
}

/// A git repository holding the fixture's declaration and tree, and nothing authoring writes.
fn declared() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a directory");
    copy(&fixture(), dir.path(), |relative| !authored(relative));
    gix::init(dir.path()).expect("a repository");
    let config = dir.path().join(".git/config");
    let mut text = fs::read_to_string(&config).expect("the repository's config");
    text.push_str("[user]\n\tname = fixture\n\temail = fixture@belmont\n");
    fs::write(&config, text).expect("the repository's config");
    dir
}

/// Authors the cluster in `dir` under `root`: seals the intakes, then locks.
fn author(root: &Seed<Root>, dir: &Path) -> Declaration {
    let repository = Repository::discover(dir).expect("the repository");
    for (source, plaintext) in INTAKES {
        repository
            .secret(root, source, plaintext)
            .expect("an intake");
    }
    Manifest::open(dir.join("clusters/dev"))
        .expect("the manifest")
        .lock(root, belmont(), nixpkgs())
        .expect("the lock")
}

// The committed intakes, lock and sealed copies are what authoring writes from the tree under the
// known-answer root, byte for byte. Sealing is deterministic, so re-authoring changes nothing.
#[test]
fn committed_fixture_is_what_authoring_writes() {
    let dir = declared();
    author(&known_root(), dir.path());
    let written: Vec<_> = walkdir(dir.path())
        .into_iter()
        .filter(|path| authored(path.strip_prefix(dir.path()).expect("below the root")))
        .collect();
    if std::env::var_os("BLESS").is_some() {
        for path in walkdir(&fixture()) {
            if authored(path.strip_prefix(fixture()).expect("below the root")) {
                fs::remove_file(path).expect("a stale authored file");
            }
        }
        copy(dir.path(), &fixture(), authored);
    }
    let committed: Vec<_> = walkdir(&fixture())
        .into_iter()
        .filter(|path| authored(path.strip_prefix(fixture()).expect("below the root")))
        .collect();
    let relative = |root: &Path, paths: &[PathBuf]| -> Vec<PathBuf> {
        paths
            .iter()
            .map(|path| path.strip_prefix(root).expect("below the root").to_owned())
            .collect()
    };
    assert_eq!(
        relative(dir.path(), &written),
        relative(&fixture(), &committed),
        "BLESS=1 re-authors the fixture after an intentional change"
    );
    for (written, committed) in written.iter().zip(&committed) {
        assert_eq!(
            fs::read(written).expect("a written file"),
            fs::read(committed).expect("a committed file"),
            "{} is not what authoring writes; BLESS=1 re-authors it",
            committed.display()
        );
    }
}

// Each host's input is a known answer: the fixture's declaration, resolutions and tree, read
// together, render it byte for byte.
#[test]
fn input_is_the_known_answer() {
    let declaration = Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
    let hosts: Vec<_> = declaration.hosts().map(|(name, _)| name.clone()).collect();
    assert_eq!(hosts, [name("dev-3"), name("local-server")]);
    for host in hosts {
        let path = tests().join("input").join(format!("{host}.json"));
        let rendered = serde_json::to_string_pretty(&declaration.input(&host).expect("the input"))
            .expect("the input renders")
            + "\n";
        if std::env::var_os("BLESS").is_some() {
            fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
            fs::write(&path, &rendered).expect("blessing");
        }
        let committed = fs::read_to_string(&path).expect("the committed input");
        assert_eq!(
            committed,
            rendered,
            "{} is not the host's input; BLESS=1 re-authors it",
            path.display()
        );
    }
}

// The input is a function of the declaration, the resolutions and the tree: one cluster read from
// two places is one declaration, with one input per host.
#[test]
fn input_holds_no_path_of_the_reader() {
    let one = tempfile::tempdir().expect("a directory");
    let two = tempfile::tempdir().expect("a directory");
    copy(&fixture(), one.path(), |_| true);
    copy(&fixture(), &two.path().join("elsewhere"), |_| true);
    let one = Declaration::open(one.path().join("clusters/dev")).expect("the first copy");
    let two =
        Declaration::open(two.path().join("elsewhere/clusters/dev")).expect("the second copy");
    assert_eq!(one, two);
    for (host, _) in one.hosts() {
        let render = |declaration: &Declaration| {
            serde_json::to_string(&declaration.input(host).expect("the input")).expect("JSON")
        };
        assert_eq!(render(&one), render(&two));
    }
}

/// Returns what opening a copy of the fixture refuses once `edit` changes one thing in it.
fn refused(case: &str, edit: impl FnOnce(&Path)) -> Error {
    let dir = tempfile::tempdir().expect("a directory");
    copy(&fixture(), dir.path(), |_| true);
    edit(dir.path());
    Declaration::open(dir.path().join("clusters/dev")).expect_err(case)
}

/// One edit that leaves a resolution uncovered: what it removes, the edit, and what the refusal
/// names.
type Case = (&'static str, Box<dyn FnOnce(&Path)>, &'static str);

/// Rewrites one file of a copy.
fn rewrite(dir: &Path, relative: &str, change: impl FnOnce(String) -> String) {
    let path = dir.join(relative);
    let text = fs::read_to_string(&path).expect("the file");
    fs::write(&path, change(text)).expect("the file");
}

/// The edits that leave a resolution uncovered, one per resolution.
fn uncovered() -> Vec<Case> {
    let lock = "clusters/dev/cluster.lock";
    vec![
        (
            "a host's id",
            Box::new(|dir| {
                rewrite(dir, lock, |text| {
                    let start = text.find("[hosts.dev-3]").expect("the host");
                    let end = text.find("[hosts.local-server]").expect("the next host");
                    format!("{}{}", &text[..start], &text[end..])
                });
            }),
            "no id for host `dev-3`",
        ),
        (
            "a service's id",
            Box::new(|dir| {
                rewrite(dir, lock, |text| {
                    text.lines()
                        .filter(|line| !line.starts_with("log = "))
                        .collect::<Vec<_>>()
                        .join("\n")
                });
            }),
            "no id for the log service on `dev-3`",
        ),
        (
            "a host the declaration lacks",
            Box::new(|dir| {
                rewrite(dir, "clusters/dev/cluster.toml", |text| {
                    text.replace("local-server = {\n", "retired = {\n")
                        .replace("[\"local-server\"]", "[\"retired\"]")
                });
            }),
            "resolves no id for host `retired`",
        ),
        (
            "a role moved to another host",
            Box::new(|dir| {
                rewrite(dir, "clusters/dev/cluster.toml", |text| {
                    text.replace(
                        "log     = { hosts = [\"dev-3\"] }",
                        "log     = { hosts = [\"local-server\"] }",
                    )
                });
            }),
            "resolves a log service on `dev-3`, which cluster.toml does not place there",
        ),
        (
            "the declared nixpkgs branch",
            Box::new(|dir| {
                rewrite(dir, "clusters/dev/cluster.toml", |text| {
                    text.replace("nixos-unstable", "nixos-26.05")
                });
            }),
            "cluster.lock pins nixpkgs `nixos-unstable` and cluster.toml declares `nixos-26.05`",
        ),
        (
            "a sealed copy of an intake",
            Box::new(|dir| {
                fs::remove_file(dir.join(
                    "clusters/dev/secrets/dev-3/users/dyl/home/.config/git/credentials.secret",
                ))
                .expect("the copy");
            }),
            "expected a sealed copy of `users/dyl/home/.config/git/credentials.secret` for `dev-3`",
        ),
        (
            "a sealed copy of a read key",
            Box::new(|dir| {
                fs::remove_file(dir.join("clusters/dev/secrets/local-server/infra"))
                    .expect("the copy");
            }),
            "expected a sealed copy of `infra` for `local-server`",
        ),
        (
            "a sealed copy that is no sealed bytes",
            Box::new(|dir| {
                fs::write(
                    dir.join("clusters/dev/secrets/local-server/belmont"),
                    b"plaintext",
                )
                .expect("the copy");
            }),
            "found bytes that do not decode",
        ),
    ]
}

// Each id the lock resolves, and each sealed copy, is covered or refused by name.
#[test]
fn coverage_refuses_each_missing_resolution() {
    for (case, edit, named) in uncovered() {
        let refusal = refused(case, edit);
        assert!(matches!(refusal, Error::Coverage(_)), "{case}: {refusal}");
        let said = chain(&refusal);
        assert!(said.contains(named), "{case}: {said}");
        assert!(said.ends_with("run `belmont lock`"), "{case}: {said}");
    }
    let refusal = refused("version 2", |dir| {
        rewrite(dir, "clusters/dev/cluster.lock", |text| {
            text.replace("version = 1", "version = 2")
        });
    });
    assert_eq!(
        refusal.to_string(),
        "expected cluster.lock of version 1 or older, found version 2"
    );
}

/// Every sealed copy in the fixture, with the associated data the input names for it.
fn copies(declaration: &Declaration) -> Vec<(Name, String, String, String)> {
    let mut copies = BTreeMap::new();
    for (host, _) in declaration.hosts() {
        let input = serde_json::to_value(declaration.input(host).expect("the input"))
            .expect("the input as JSON");
        for file in input["spec"]["files"].as_array().expect("files") {
            if let Some(copy) = file["copy"].as_str() {
                let source = file["src"].as_str().expect("a source").to_owned();
                let destination = file["destination"]
                    .as_str()
                    .expect("a destination")
                    .to_owned();
                copies.insert((host.clone(), copy.to_owned()), (source, destination));
            }
        }
        if let Some(builder) = input["spec"]["roles"].get("builder") {
            for credential in builder["credentials"]
                .as_object()
                .expect("credentials")
                .values()
            {
                let copy = credential["copy"].as_str().expect("a copy").to_owned();
                let source = credential["src"].as_str().expect("a source").to_owned();
                let destination = credential["destination"]
                    .as_str()
                    .expect("a name")
                    .to_owned();
                copies.insert((host.clone(), copy), (source, destination));
            }
        }
    }
    copies
        .into_iter()
        .map(|((host, copy), (source, destination))| (host, copy, source, destination))
        .collect()
}

// A sealed copy opens for its own host, with its own source and destination, and for no other.
#[test]
fn copy_opens_at_its_host_source_and_destination_alone() {
    let declaration = Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
    let cluster = known_root().child(&name("dev"));
    let copies = copies(&declaration);
    assert_eq!(copies.len(), 5, "{copies:?}");
    let keys = Repositories::<ReadKey>::from(&known_root());
    for (host, copy, source, destination) in &copies {
        let sealed = Sealed::try_from(fs::read(fixture().join(copy)).expect("the copy").as_slice())
            .expect("sealed bytes");
        let seed = cluster.child(host);
        let opened = seed
            .open(&[source.as_bytes(), destination.as_bytes()], &sealed)
            .expect("its own copy opens");
        let expected = INTAKES
            .iter()
            .find(|(intake, _)| intake == source)
            .map(|(_, plaintext)| plaintext.to_vec())
            .or_else(|| {
                keys.iter()
                    .find(|(name, _)| name == source)
                    .map(|(_, key)| key.to_bytes().to_vec())
            })
            .expect("a known plaintext");
        assert_eq!(*opened, expected, "{copy}");
        for other in ["dev-3", "local-server"].map(name) {
            if &other != host {
                let refused = cluster
                    .child(&other)
                    .open(&[source.as_bytes(), destination.as_bytes()], &sealed);
                assert!(refused.is_err(), "{copy} opened for {other}");
            }
        }
        for (other_source, other_destination) in [
            (source.as_str(), "/elsewhere"),
            ("users/dyl/home/.elsewhere.secret", destination.as_str()),
        ] {
            let refused = seed.open(
                &[other_source.as_bytes(), other_destination.as_bytes()],
                &sealed,
            );
            assert!(
                refused.is_err(),
                "{copy} opened at {other_source} {other_destination}"
            );
        }
    }
}

// A host's credential carries the root's id, its cluster's and the log's, and only the root the
// lock was authored under mints one.
#[test]
fn credential_is_minted_under_the_lock_root() {
    let declaration = Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
    let root = known_root();
    let credential = declaration
        .credential(&root, &name("local-server"))
        .expect("a credential");
    assert_eq!(credential.root(), root.id());
    assert_eq!(credential.cluster(), declaration.id());
    let host = root.child(&name("dev")).child(&name("local-server"));
    assert_eq!(credential.seed().id(), host.id());
    let log = root
        .child(&name("dev"))
        .child(&name("dev-3"))
        .child(&name("log"))
        .id();
    assert_eq!(credential.bootstrap().log, log);
    let refusal = declaration
        .credential(&Seed::<Root>::generate(), &name("local-server"))
        .expect_err("another root");
    assert!(matches!(refusal, Error::Coverage(_)), "{refusal}");
}

// A secret is sealed only at a path the lock places.
#[test]
fn secret_is_sealed_at_a_placement_alone() {
    let dir = declared();
    let repository = Repository::discover(dir.path()).expect("the repository");
    let root = Seed::<Root>::generate();
    for source in [
        "users/dyl/home/.netrc",
        "users/dyl/.netrc.secret",
        "clusters/dev/token.secret",
        "/users/dyl/home/.netrc.secret",
        "users/dyl/home/../home/.netrc.secret",
    ] {
        let refusal = repository
            .secret(&root, source, b"hunter2")
            .expect_err(source);
        assert!(
            matches!(refusal, Error::Value { .. }),
            "{source}: {refusal}"
        );
    }
}
