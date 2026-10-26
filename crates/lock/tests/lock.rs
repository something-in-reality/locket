//! The crate against a real tree, through its public surface. `tests/fixture/` is a data
//! repository whose intakes, `cluster.lock` and sealed copies are what authoring writes under the
//! known-answer root. `BLESS=1` re-authors them.

use std::fs;
use std::path::{Path, PathBuf};

use identity::{Name, Root, Seed};
use lock::placement::{Content, SealedCopy};
use lock::role::{Inputs, Role};
use lock::{Declaration, Error, Intake, Manifest, Nixpkgs, ObjectId, Repositories, Repository};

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
        revision: "3ec636362e1816bc2f0888fa0fa2c69f1bc9e504"
            .parse()
            .expect("an object id"),
        hash: "sha256-rZLrzrC6i+jnTAlvPZHogKDulY7WWDEv9hJeHieO7Zw="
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
    let workdir = repository.workdir().expect("a working tree");
    for (source, plaintext) in INTAKES {
        source
            .parse::<Intake>()
            .expect("an intake's source")
            .write(root, workdir, plaintext)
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

// A declaration is a function of the cluster's files: one cluster read from two places is one
// declaration, every host resolved alike.
#[test]
fn declaration_holds_no_path_of_the_reader() {
    let one = tempfile::tempdir().expect("a directory");
    let two = tempfile::tempdir().expect("a directory");
    copy(&fixture(), one.path(), |_| true);
    copy(&fixture(), &two.path().join("elsewhere"), |_| true);
    let one = Declaration::open(one.path().join("clusters/dev")).expect("the first copy");
    let two =
        Declaration::open(two.path().join("elsewhere/clusters/dev")).expect("the second copy");
    assert_eq!(one, two);
}

/// Returns what opening a copy of the fixture refuses once `edit` changes one thing in it.
fn refused(case: &str, edit: impl FnOnce(&Path)) -> Error {
    let dir = tempfile::tempdir().expect("a directory");
    copy(&fixture(), dir.path(), |_| true);
    edit(dir.path());
    Declaration::open(dir.path().join("clusters/dev")).expect_err(case)
}

/// One edit that leaves a resolution uncovered: what it removes, the edit, the refusal it meets,
/// and what the refusal names.
type Case = (
    &'static str,
    Box<dyn FnOnce(&Path)>,
    fn(&Error) -> bool,
    &'static str,
);

/// Rewrites one file of a copy.
fn rewrite(dir: &Path, relative: &str, change: impl FnOnce(String) -> String) {
    let path = dir.join(relative);
    let text = fs::read_to_string(&path).expect("the file");
    fs::write(&path, change(text)).expect("the file");
}

/// The edits that leave an id or a pin uncovered, one per resolution.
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
            |error| matches!(error, Error::MissingId { role: None, .. }),
            "an id for host `dev-3`; run `belmont lock`",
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
            |error| {
                matches!(
                    error,
                    Error::MissingId {
                        role: Some(Role::Log),
                        ..
                    }
                )
            },
            "an id for the log service on `dev-3`; run `belmont lock`",
        ),
        (
            "a host the declaration lacks",
            Box::new(|dir| {
                rewrite(dir, "clusters/dev/cluster.toml", |text| {
                    text.replace("local-server = {\n", "retired = {\n")
                        .replace("[\"local-server\"]", "[\"retired\"]")
                });
            }),
            |error| matches!(error, Error::MissingId { role: None, .. }),
            "an id for host `retired`; run `belmont lock`",
        ),
        (
            "a role moved to another host",
            Box::new(|dir| {
                rewrite(dir, "clusters/dev/cluster.toml", |text| {
                    text.replace("log     = [\"dev-3\"]", "log     = [\"local-server\"]")
                });
            }),
            |error| matches!(error, Error::Coverage(_)),
            "the services cluster.toml places on `dev-3`, found a log service beyond them; run \
             `belmont lock`",
        ),
        (
            "the declared nixpkgs branch",
            Box::new(|dir| {
                rewrite(dir, "clusters/dev/cluster.toml", |text| {
                    text.replace("nixos-unstable", "nixos-26.05")
                });
            }),
            |error| matches!(error, Error::Coverage(_)),
            "expected cluster.lock to pin nixpkgs `nixos-26.05`, as cluster.toml declares, found \
             `nixos-unstable`; run `belmont lock`",
        ),
    ]
}

/// The edits that leave a sealed copy uncovered, one per kind of copy, and the edit that removes
/// the lock.
fn uncovered_copies() -> Vec<Case> {
    vec![
        (
            "a sealed copy of an intake",
            Box::new(|dir| {
                fs::remove_file(dir.join(
                    "clusters/dev/secrets/dev-3/users/dyl/home/.config/git/credentials.secret",
                ))
                .expect("the copy");
            }),
            |error| matches!(error, Error::MissingCopy { .. }),
            "secrets/dev-3/users/dyl/home/.config/git/credentials.secret, found none; run \
             `belmont lock`",
        ),
        (
            "a sealed copy of a read key",
            Box::new(|dir| {
                fs::remove_file(dir.join("clusters/dev/secrets/local-server/infra"))
                    .expect("the copy");
            }),
            |error| matches!(error, Error::MissingCopy { .. }),
            "secrets/local-server/infra, found none; run `belmont lock`",
        ),
        (
            "a sealed copy that is no sealed bytes",
            Box::new(|dir| {
                // Version 1, then a length past the bytes that follow it.
                fs::write(
                    dir.join("clusters/dev/secrets/local-server/belmont"),
                    b"\x00plaintext",
                )
                .expect("the copy");
            }),
            |error| matches!(error, Error::Sealed { .. }),
            "secrets/local-server/belmont: expected sealed bytes, found bytes that do not decode",
        ),
        (
            "the lock",
            Box::new(|dir| {
                fs::remove_file(dir.join("clusters/dev/cluster.lock")).expect("the lock");
            }),
            |error| matches!(error, Error::NoLock { .. }),
            "clusters/dev/cluster.lock, found none; run `belmont lock`",
        ),
    ]
}

// Each id the lock resolves, each sealed copy, and the lock itself is covered or refused by name.
#[test]
fn coverage_refuses_each_missing_resolution() {
    for (case, edit, refuses, named) in uncovered().into_iter().chain(uncovered_copies()) {
        let refusal = refused(case, edit);
        assert!(refuses(&refusal), "{case}: {refusal}");
        let said = chain(&refusal);
        assert!(said.contains(named), "{case}: {said}");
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

/// Every sealed copy the fixture's hosts receive: each sealed file's and each read key's.
fn copies(declaration: &Declaration) -> Vec<(Name, SealedCopy)> {
    let mut copies = Vec::new();
    for host in declaration.hosts() {
        for file in host.files() {
            if let Content::Copy(copy) = &file.content {
                copies.push((host.name().clone(), copy.clone()));
            }
        }
        if let Some(Inputs::Builder(builder)) = host
            .roles()
            .get(&Role::Builder)
            .map(|service| &service.inputs)
        {
            for (_, copy) in builder.read_keys.iter() {
                copies.push((host.name().clone(), copy.clone()));
            }
        }
    }
    copies
}

// A sealed copy opens for its own host, with its own source and destination, and for no other.
#[test]
fn copy_opens_at_its_host_source_and_destination_alone() {
    let declaration = Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
    let cluster = known_root().child(&name("dev"));
    let copies = copies(&declaration);
    assert_eq!(copies.len(), 5, "{copies:?}");
    let keys = Repositories::read_keys(&known_root());
    for (
        host,
        SealedCopy {
            sealed,
            associated_data: [source, destination],
        },
    ) in &copies
    {
        let seed = cluster.child(host);
        let opened = seed
            .open(&[source.as_bytes(), destination.as_bytes()], sealed)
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
        assert_eq!(*opened, expected, "{host}: {source}");
        for other in ["dev-3", "local-server"].map(name) {
            if &other != host {
                let refused = cluster
                    .child(&other)
                    .open(&[source.as_bytes(), destination.as_bytes()], sealed);
                assert!(refused.is_err(), "{source} opened for {other}");
            }
        }
        for (other_source, other_destination) in [
            (source.as_str(), "/elsewhere"),
            ("users/dyl/home/.elsewhere.secret", destination.as_str()),
        ] {
            let refused = seed.open(
                &[other_source.as_bytes(), other_destination.as_bytes()],
                sealed,
            );
            assert!(
                refused.is_err(),
                "{source} opened at {other_source} {other_destination}"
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
    let host = declaration.host(&name("local-server")).expect("the host");
    let credential = declaration.credential(&root, host).expect("a credential");
    assert_eq!(credential.root(), root.id());
    assert_eq!(credential.cluster(), declaration.id());
    let seed = root.child(&name("dev")).child(&name("local-server"));
    assert_eq!(credential.seed().id(), seed.id());
    let log = root
        .child(&name("dev"))
        .child(&name("dev-3"))
        .child(&name("log"))
        .id();
    assert_eq!(credential.bootstrap().log, log);
    let refusal = declaration
        .credential(&Seed::<Root>::generate(), host)
        .expect_err("another root");
    assert!(matches!(refusal, Error::Root { .. }), "{refusal}");
    let refusal = declaration
        .host(&name("ghost"))
        .expect_err("an undeclared host");
    assert!(matches!(refusal, Error::UnknownHost { .. }), "{refusal}");
}
