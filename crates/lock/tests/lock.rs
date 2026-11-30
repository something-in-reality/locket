//! The crate against a real tree, through its public surface. `tests/fixture/` is an infra
//! directory whose secrets and `cluster.lock` are what authoring writes under the known-answer
//! root, with the resolution stubbed. `BLESS=1` re-authors them.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use identity::{Name, Root, Seed, UserName};
use lock::{Class, Declaration, Error, InputName, Manifest, Pin, Secret, Update};
use nix::{FileSystemObject, FlakeRef};
use protocol::Role;
use protocol::process::{Content, RekeyedSecret};

/// The known-answer root: the bytes 0 to 31, as identity's vectors use it.
const ROOT: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

/// The fixture's secrets and their plaintexts.
const SECRETS: [(&str, &[u8]); 2] = [
    (
        "settings/tuning/root/var/lib/secrets/token.secret",
        b"a token for every host\n",
    ),
    (
        "users/dyl/home/.config/git/credentials.secret",
        b"https://dyl:hunter2@github.com\n",
    ),
];

/// The locked reference of each reference the fixture names, as the stubbed resolution answers it.
const RESOLUTIONS: [(&str, &str); 4] = [
    (
        "github:something-in-reality/alt",
        "github:something-in-reality/alt/0123456789abcdef0123456789abcdef01234567?narHash=sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA%3D",
    ),
    (
        "github:012-dev/belmont",
        "github:012-dev/belmont/8d70653a2305f76bba65abd233e9fd2c9d0a5519?narHash=sha256-xGE8dfzjbWHHBekBW4Vol8kArlK65oTCSG/bVNcyYDc%3D",
    ),
    (
        "github:NixOS/nixpkgs/nixos-unstable",
        "github:NixOS/nixpkgs/3ec636362e1816bc2f0888fa0fa2c69f1bc9e504?narHash=sha256-rZLrzrC6i%2BjnTAlvPZHogKDulY7WWDEv9hJeHieO7Zw%3D",
    ),
    (
        "github:nix-darwin/nix-darwin",
        "github:nix-darwin/nix-darwin/ff0e21a414d4547183396da1b44a66f2577b65e9?narHash=sha256-%2BRpTlcdh9KqZ%2BZiLkNSTvibQWm935EcIdBzRPCTFsrQ%3D",
    ),
];

const NIXPKGS: &str = "github:NixOS/nixpkgs/nixos-unstable";
const NIX_DARWIN: &str = "github:nix-darwin/nix-darwin";
const BELMONT: &str = "github:012-dev/belmont";
const ALT: &str = "github:something-in-reality/alt";

/// Returns the update that resolves again the pins of the inputs `names`.
fn named(names: &[&str]) -> Update {
    Update::Named(
        names
            .iter()
            .map(|name| name.parse::<InputName>().expect("an input's name"))
            .collect(),
    )
}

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

/// Returns the pin the stubbed resolution resolves `reference` to.
fn pinned(reference: &str) -> Pin {
    let (_, locked) = RESOLUTIONS
        .iter()
        .find(|(known, _)| *known == reference)
        .expect("a reference the fixture names");
    Pin {
        reference: FlakeRef::from(reference.to_owned()),
        locked: FlakeRef::from((*locked).to_owned()),
    }
}

// A refusal and its causes, as `tracing` renders one.
fn chain(error: &dyn std::error::Error) -> String {
    std::iter::successors(Some(error), |e| e.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

/// Copies every file below `from` into `to` that `keep` accepts, by infra-relative path.
fn copy(from: &Path, to: &Path, keep: impl Fn(&Path) -> bool) {
    for entry in files(from) {
        let relative = entry.strip_prefix(from).expect("below the root");
        if keep(relative) {
            let target = to.join(relative);
            fs::create_dir_all(target.parent().expect("a directory")).expect("directories");
            fs::copy(&entry, &target).expect("a copy");
        }
    }
}

/// Returns every file below `root`, sorted.
fn files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("a directory") {
            let path = entry.expect("an entry").path();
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

/// Returns each file below `root` that authoring writes, by infra-relative path, with its bytes.
fn authored_files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    files(root)
        .into_iter()
        .filter_map(|path| {
            let relative = path.strip_prefix(root).expect("below the root").to_owned();
            authored(&relative).then(|| (relative, fs::read(&path).expect("a file")))
        })
        .collect()
}

/// Whether an infra-relative path is something authoring writes.
fn authored(relative: &Path) -> bool {
    let text = relative.to_string_lossy();
    text.ends_with(".secret") || text == LOCKFILE
}

/// A copy of the whole fixture.
fn fixture_copy() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a directory");
    copy(&fixture(), dir.path(), |_| true);
    dir
}

/// Locks the cluster in `dir` under the known-answer root, resolving again the pins `update`
/// names, recording each reference the stubbed resolution resolves in `calls`.
async fn update(
    dir: &Path,
    update: &Update,
    calls: &RefCell<Vec<String>>,
) -> lock::Result<Declaration> {
    Manifest::open(dir.join("clusters/dev"))?
        .lock(&known_root(), update, async |_, reference: &FlakeRef| {
            calls.borrow_mut().push(reference.to_string());
            Ok(pinned(&reference.to_string()))
        })
        .await
}

/// Opens the cluster of the infra directory `dir` under the known-answer root, refusing to
/// resolve a pin.
async fn open(dir: &Path) -> lock::Result<Declaration> {
    Manifest::open(dir.join("clusters/dev"))?
        .lock(
            &known_root(),
            &Update::default(),
            async |name, _: &FlakeRef| -> lock::Result<Pin> {
                panic!("expected cluster.lock to pin {name}")
            },
        )
        .await
}

// The committed secrets, lock and rekeyed secrets are what authoring writes from the tree under the
// known-answer root, byte for byte, with every pin the caller lacks resolved once.
#[tokio::test]
async fn committed_fixture_is_what_authoring_writes() {
    let dir = tempfile::tempdir().expect("a directory");
    copy(&fixture(), dir.path(), |relative| !authored(relative));
    let root = known_root();
    for (source, plaintext) in SECRETS {
        source
            .parse::<Secret>()
            .expect("a secret's source")
            .write(&root, dir.path(), plaintext)
            .expect("a secret");
    }
    let calls = RefCell::default();
    update(dir.path(), &Update::default(), &calls)
        .await
        .expect("the lock");
    assert_eq!(calls.into_inner(), [ALT, BELMONT, NIX_DARWIN, NIXPKGS]);
    assert!(!dir.path().join("clusters/dev/secrets").exists());
    if std::env::var_os("BLESS").is_some() {
        for (relative, _) in authored_files(&fixture()) {
            fs::remove_file(fixture().join(relative)).expect("a stale authored file");
        }
        copy(dir.path(), &fixture(), authored);
    }
    let written = authored_files(dir.path());
    let committed = authored_files(&fixture());
    let paths = |files: &[(PathBuf, Vec<u8>)]| {
        files
            .iter()
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        paths(&written),
        paths(&committed),
        "BLESS=1 re-authors the fixture after an intentional change"
    );
    for ((path, written), (_, committed)) in written.iter().zip(&committed) {
        assert_eq!(
            written,
            committed,
            "{} is not what authoring writes; BLESS=1 re-authors it",
            path.display()
        );
    }
}

// A second lock of an unchanged cluster keeps every pin, writes the same bytes, and resolves to
// the same declaration: every host's configuration, its rekeyed secrets included, is equal.
#[tokio::test]
async fn locking_again_keeps_pins_and_writes_nothing_new() {
    let dir = fixture_copy();
    let before = authored_files(dir.path());
    let calls = RefCell::default();
    let declaration = update(dir.path(), &Update::default(), &calls)
        .await
        .expect("the lock");
    assert_eq!(calls.into_inner(), Vec::<String>::new());
    assert_eq!(authored_files(dir.path()), before);
    let again = update(dir.path(), &Update::default(), &RefCell::default())
        .await
        .expect("the lock");
    assert_eq!(declaration, again);
    assert!(!rekeyed(&declaration).is_empty());
    let opened = open(&fixture()).await.expect("the fixture");
    assert_eq!(
        declaration.hosts().collect::<Vec<_>>(),
        opened.hosts().collect::<Vec<_>>()
    );
}

// `update` resolves again the pins it names and keeps every other; `cluster.lock` changes only in
// the pin that moved.
#[tokio::test]
async fn update_resolves_the_named_pins_alone() {
    let dir = fixture_copy();
    let calls = RefCell::default();
    for (input, reference) in [
        ("nixpkgs", NIXPKGS),
        ("belmont", BELMONT),
        ("nix-darwin", NIX_DARWIN),
        ("alt", ALT),
    ] {
        update(dir.path(), &named(&[input]), &calls)
            .await
            .expect("the lock");
        assert_eq!(calls.take(), [reference], "{input}");
    }
    update(dir.path(), &Update::Every, &calls)
        .await
        .expect("the lock");
    assert_eq!(calls.take(), [ALT, BELMONT, NIX_DARWIN, NIXPKGS]);
    let refusal = update(dir.path(), &named(&["home-manager"]), &calls)
        .await
        .expect_err("an input the declaration does not name");
    assert_eq!(
        refusal.to_string(),
        "expected an input the declaration names to update, found `home-manager`"
    );
    assert!(calls.take().is_empty());
}

// A fragment states its inputs beside its modules: the host that imports it holds each pinned,
// and a host that does not holds none. Dropping the feature drops its pin from cluster.lock, and
// one name stated with two references is refused, naming both files.
#[tokio::test]
async fn fragment_states_its_inputs_and_its_hosts_hold_them() {
    let declaration = open(&fixture()).await.expect("the fixture");
    let laptop = declaration.host(&name("laptop")).expect("the host");
    let alt: InputName = "alt".parse().expect("an input's name");
    assert_eq!(
        laptop.inputs().iter().collect::<Vec<_>>(),
        [(&alt, &pinned(ALT))]
    );
    let dev = declaration.host(&name("dev-3")).expect("the host");
    assert!(dev.inputs().is_empty());

    let dir = fixture_copy();
    rewrite(dir.path(), MANIFEST, |text| {
        let features = "features     = [\"alt\", \"shell\"],";
        assert!(text.contains(features), "{MANIFEST} holds {features}");
        text.replacen(features, "features     = [\"shell\"],", 1)
    });
    let calls = RefCell::default();
    let declaration = update(dir.path(), &Update::default(), &calls)
        .await
        .expect("the lock");
    assert!(calls.into_inner().is_empty());
    let laptop = declaration.host(&name("laptop")).expect("the host");
    assert!(laptop.inputs().is_empty());
    let lock = fs::read_to_string(dir.path().join(LOCKFILE)).expect("cluster.lock");
    assert!(!lock.contains("[pins.alt]"), "{lock}");

    let refusal = refused("one input of two references", |dir| {
        fs::write(
            dir.join("features/base/alt.nix"),
            "{ inputs.alt = \"github:example/alt\"; }\n",
        )
        .expect("a fragment");
    })
    .await;
    assert!(matches!(refusal, Error::Declared(_)), "{refusal:?}");
    assert_eq!(
        refusal.to_string(),
        "expected one reference for the input `alt`, found `github:something-in-reality/alt` in \
         `features/alt/alt.nix` and `github:example/alt` in `features/base/alt.nix`"
    );
    let refusal = refused("an input of [cluster]'s name", |dir| {
        fs::write(
            dir.join("features/base/nixpkgs.nix"),
            "{ inputs.nixpkgs = \"github:NixOS/nixpkgs/nixos-25.05\"; }\n",
        )
        .expect("a fragment");
    })
    .await;
    assert!(
        refusal
            .to_string()
            .contains("in `clusters/dev/cluster.toml` and"),
        "{refusal}"
    );
}

// With a local flake as belmont's source and nix resolving it: a lock keeps the recorded pin when
// the flake moves, `update` names belmont and moves that pin, and nixpkgs' pin stays.
#[tokio::test]
#[ignore = "needs nix to resolve a flake"]
async fn update_moves_a_resolved_pin_and_no_other() {
    let dir = fixture_copy();
    let flake = tempfile::tempdir().expect("a directory");
    let write = |text: &str| {
        fs::write(
            flake.path().join("flake.nix"),
            format!("{{ outputs = _: {{ }}; }} # {text}\n"),
        )
        .expect("the flake");
    };
    write("one");
    rewrite(dir.path(), MANIFEST, |text| {
        text.replacen(
            "\"github:012-dev/belmont\"",
            &format!(
                "\"path:{}\"",
                flake.path().canonicalize().expect("a path").display()
            ),
            1,
        )
    });
    let resolve = async |name: &InputName, reference: &FlakeRef| {
        if name.as_str() == InputName::BELMONT {
            Pin::resolve(reference).await
        } else {
            panic!("expected cluster.lock to keep {name}'s pin")
        }
    };
    let lock = |update: &'static [&'static str]| {
        let dir = dir.path().join("clusters/dev");
        async move {
            Manifest::open(&dir)?
                .lock(&known_root(), &named(update), resolve)
                .await
        }
    };
    let first = lock(&[]).await.expect("the first lock");
    assert!(
        first.belmont().locked.to_string().contains("narHash="),
        "{}",
        first.belmont().locked
    );
    write("two");
    let kept = lock(&[]).await.expect("a lock");
    assert_eq!(kept.belmont(), first.belmont());
    let moved = lock(&["belmont"]).await.expect("an update");
    assert_ne!(moved.belmont(), first.belmont());
    assert_eq!(moved.nixpkgs(), first.nixpkgs());
    let again = lock(&[]).await.expect("a lock");
    assert_eq!(again.belmont(), moved.belmont());
}

// Removing a pin's entry from cluster.lock resolves that pin again, and only that pin, as every
// verb that opens a declaration does.
#[tokio::test]
async fn removed_pin_resolves_again_alone() {
    let dir = fixture_copy();
    let before = authored_files(dir.path());
    rewrite(dir.path(), LOCKFILE, |text| without_pin(&text, "nixpkgs"));
    let calls = RefCell::default();
    update(dir.path(), &Update::default(), &calls)
        .await
        .expect("the lock");
    assert_eq!(calls.into_inner(), [NIXPKGS]);
    assert_eq!(authored_files(dir.path()), before);
}

// A declaration is a function of the cluster's files: one cluster read from two places is one
// declaration, every host resolved alike.
#[tokio::test]
async fn declaration_holds_no_path_of_the_reader() {
    let one = fixture_copy();
    let two = tempfile::tempdir().expect("a directory");
    copy(&fixture(), &two.path().join("elsewhere"), |_| true);
    let one = open(one.path()).await.expect("the first copy");
    let two = open(&two.path().join("elsewhere"))
        .await
        .expect("the second copy");
    assert_eq!(one, two);
}

const LOCKFILE: &str = "clusters/dev/cluster.lock";
const MANIFEST: &str = "clusters/dev/cluster.toml";

/// Returns `cluster.lock`'s text less the entry of the pin of the input `name`.
fn without_pin(text: &str, name: &str) -> String {
    let header = format!("[pins.{name}]");
    let mut skipping = false;
    text.lines()
        .filter(|line| {
            if line.starts_with('[') {
                skipping = *line == header;
            }
            !skipping
        })
        .map(|line| format!("{line}\n"))
        .collect()
}

/// Rewrites one file of a copy.
fn rewrite(dir: &Path, relative: &str, change: impl FnOnce(String) -> String) {
    let path = dir.join(relative);
    let text = fs::read_to_string(&path).expect("the file");
    fs::write(&path, change(text)).expect("the file");
}

/// Returns what opening a copy of the fixture refuses once `edit` changes one thing in it.
async fn refused(case: &str, edit: impl FnOnce(&Path)) -> Error {
    let dir = fixture_copy();
    edit(dir.path());
    open(dir.path()).await.expect_err(case)
}

/// One edit to a copy of the fixture: what it breaks, the edit, the refusal it meets, and what the
/// refusal names.
type Case = (
    &'static str,
    Box<dyn FnOnce(&Path)>,
    fn(&Error) -> bool,
    &'static str,
);

/// Returns the case that replaces `from` with `to` in the file at `relative`.
fn edited(
    case: &'static str,
    relative: &'static str,
    from: &'static str,
    to: &'static str,
    refuses: fn(&Error) -> bool,
    named: &'static str,
) -> Case {
    (
        case,
        Box::new(move |dir| {
            rewrite(dir, relative, |text| {
                assert!(text.contains(from), "{case}: {relative} holds {from}");
                text.replacen(from, to, 1)
            });
        }),
        refuses,
        named,
    )
}

fn declared(error: &Error) -> bool {
    matches!(error, Error::Declared(_))
}

fn toml(error: &Error) -> bool {
    matches!(error, Error::Toml { .. })
}

/// The edits that break the declaration's relations, its secrets, or its resolutions.
fn cases() -> Vec<Case> {
    vec![
        (
            "a secret that is no sealed bytes",
            Box::new(|dir| {
                // Version 1, then a length past the bytes that follow it.
                fs::write(
                    dir.join("settings/tuning/root/var/lib/secrets/token.secret"),
                    b"\x00plaintext",
                )
                .expect("the secret");
            }),
            |error| matches!(error, Error::Sealed { .. }),
            "settings/tuning/root/var/lib/secrets/token.secret: expected sealed bytes",
        ),
        edited(
            "a role naming an undeclared host",
            MANIFEST,
            OBJECT,
            "object  = [\"laptop\", \"dev-4\"]",
            declared,
            "role `object` names host `dev-4`, which neither [nixos.hosts] nor [darwin.hosts] \
             declares",
        ),
        edited(
            "a guest on a host of another architecture",
            MANIFEST,
            "hypervisor   = \"laptop\"",
            "hypervisor   = \"local-server\"",
            declared,
            "host `dev-3`: expected the architecture of its hypervisor `local-server`, found \
             another",
        ),
        edited(
            "one name in both classes",
            MANIFEST,
            "laptop = {",
            "dev-5 = {",
            declared,
            "expected each host in one of [nixos.hosts] and [darwin.hosts], found `dev-5` in both",
        ),
        edited(
            "a darwin host without nix-darwin",
            MANIFEST,
            "nix-darwin    = \"github:nix-darwin/nix-darwin\"\n",
            "",
            declared,
            "expected `nix-darwin` in [cluster], the nix-darwin that composes the darwin host \
             `laptop`, found none",
        ),
        edited(
            "two hosts for the log",
            MANIFEST,
            "log     = \"laptop\"",
            "log     = [\"laptop\", \"dev-3\"]",
            toml,
            "invalid type: sequence, expected a string",
        ),
        edited(
            "the log on another host",
            MANIFEST,
            "log     = \"laptop\"",
            "log     = \"dev-3\"",
            |error| matches!(error, Error::LogMoved { .. }),
            "expected [roles] log to name `laptop`, the log's host cluster.lock pins, found \
             `dev-3`; moving the log to another host is not built",
        ),
        (
            "a cluster.lock of another root",
            Box::new(|dir| {
                rewrite(dir, LOCKFILE, |text| {
                    let start = text.find("id = \"").expect("the cluster's id") + 6;
                    let other = "1".repeat(64);
                    format!("{}{other}{}", &text[..start], &text[start + 64..])
                });
            }),
            |error| matches!(error, Error::Root { .. }),
            "expected the root that derives cluster id",
        ),
    ]
}

// Each relation the declaration holds and each resolution cluster.lock pins is refused by name
// when it fails, and the refusal leaves cluster.lock as it was.
#[tokio::test]
async fn declaration_refuses_each_broken_relation() {
    for (case, edit, refuses, named) in cases() {
        let refusal = refused(case, edit).await;
        let said = chain(&refusal);
        assert!(refuses(&refusal), "{case}: {said}");
        assert!(said.contains(named), "{case}: {said}");
    }
    let refusal = refused("version 4", |dir| {
        rewrite(dir, LOCKFILE, |text| {
            text.replace("version = 5", "version = 4")
        });
    })
    .await;
    assert_eq!(
        refusal.to_string(),
        "expected cluster.lock of version 5, found version 4; remove it to resolve every pin again"
    );
}

/// Every rekeyed secret the fixture's hosts read, with the host and the plaintext it seals.
fn rekeyed(declaration: &Declaration) -> Vec<(Name, RekeyedSecret, Vec<u8>)> {
    let plaintext = |source: &str| {
        SECRETS
            .iter()
            .find(|(secret, _)| *secret == source)
            .map(|(_, plaintext)| plaintext.to_vec())
            .expect("a known secret")
    };
    let mut rekeyed = Vec::new();
    for host in declaration.hosts() {
        for file in host.files() {
            if let Content::Secret(secret) = &file.content {
                let plaintext = plaintext(&secret.associated_data[0]);
                rekeyed.push((host.name().clone(), secret.clone(), plaintext));
            }
        }
    }
    rekeyed
}

// A rekeyed secret opens for its own host, with its own associated data, to its own plaintext,
// and for no other host.
#[tokio::test]
async fn rekeyed_secret_opens_at_its_host_and_associated_data_alone() {
    let declaration = open(&fixture()).await.expect("the fixture");
    let cluster = known_root().child(&name("dev"));
    let rekeyed = rekeyed(&declaration);
    assert_eq!(rekeyed.len(), 4, "{rekeyed:?}");
    for (host, secret, plaintext) in &rekeyed {
        let [source, destination] = &secret.associated_data;
        let associated_data = [source.as_bytes(), destination.as_bytes()];
        let opened = cluster
            .child(host)
            .open(&associated_data, &secret.sealed)
            .expect("its own secret opens");
        assert_eq!(*opened, *plaintext, "{host}: {source}");
        for other in ["dev-3", "local-server"].map(name) {
            if &other != host {
                let refused = cluster.child(&other).open(&associated_data, &secret.sealed);
                assert!(refused.is_err(), "{source} opened for {other}");
            }
        }
        let refused = cluster
            .child(host)
            .open(&[source.as_bytes(), b"/elsewhere"], &secret.sealed);
        assert!(refused.is_err(), "{source} opened at /elsewhere");
    }
}

// Each host holds its roles, its builder and its users; a plain file is its store copy, and a
// sealed file is the secret rekeyed for its host.
#[tokio::test]
async fn hosts_resolve_their_roles_users_and_files() {
    let declaration = open(&fixture()).await.expect("the fixture");
    let server = declaration.host(&name("local-server")).expect("the host");
    let dev = declaration.host(&name("dev-3")).expect("the host");
    let roles = declaration.topology().roles();
    let laptop = declaration.host(&name("laptop")).expect("the host");
    let plain = declaration.host(&name("dev-5")).expect("the host");
    let held = |host: &lock::Host| roles.held(host.name()).collect::<Vec<_>>();
    assert_eq!(held(laptop), [Role::Log, Role::Object, Role::Builder]);
    assert_eq!(held(server), [Role::Object, Role::Builder]);
    assert_eq!(held(dev), [Role::Builder]);
    assert!(held(plain).is_empty());
    for host in [laptop, server, dev] {
        assert_eq!(declaration.builder(host), Some(host));
        assert_eq!(host.emulated_systems(), &BTreeSet::new());
    }
    assert_eq!(declaration.builder(plain), Some(dev));
    assert_eq!(declaration.nixpkgs(), &pinned(NIXPKGS));
    assert_eq!(declaration.nix_darwin(), Some(&pinned(NIX_DARWIN)));
    assert_eq!(declaration.belmont(), &pinned(BELMONT));
    let guest = dev.guest().expect("a guest");
    assert_eq!(
        (guest.hypervisor(), guest.memory(), guest.disk()),
        (&name("laptop"), 12 << 30, 64 << 30)
    );
    let guests: Vec<_> = declaration.guests(laptop).map(lock::Host::name).collect();
    assert_eq!(guests, [&name("dev-3")]);
    assert_eq!(declaration.guests(dev).count(), 0);
    assert_eq!(
        declaration.hypervisor(dev).map(lock::Host::name),
        Some(&name("laptop"))
    );
    assert!(declaration.hypervisor(laptop).is_none());
    for host in [server, dev] {
        let users: Vec<_> = host.users().iter().map(UserName::as_str).collect();
        assert_eq!(users, ["dyl"]);
    }

    let content = |host: &lock::Host, destination: &str| {
        host.files()
            .iter()
            .find(|file| file.destination.as_str() == destination)
            .map(|file| file.content.clone())
            .expect("a managed file")
    };
    assert_eq!(
        content(dev, "/home/dyl/.config/git/config"),
        Content::Source("users/dyl/home/.config/git/config".into())
    );
    assert_eq!(
        content(dev, "/home/dyl/.zshrc"),
        Content::Source("features/shell/zsh/home/.zshrc".into())
    );
    assert_eq!(
        content(server, "/etc/issue"),
        Content::Source("settings/tuning/root/etc/issue".into())
    );
    assert!(matches!(
        content(dev, "/home/dyl/.config/git/credentials"),
        Content::Secret(_)
    ));
}

// A darwin host is a host of the cluster: the topology names it by its id, and it holds what its
// imports compose, a feature group as a NixOS host importing it does, with its files below
// `/Users` and in macOS's groups.
#[tokio::test]
async fn darwin_host_is_a_host_of_the_cluster() {
    let declaration = open(&fixture()).await.expect("the fixture");
    let laptop = declaration.host(&name("laptop")).expect("the host");
    assert_eq!(laptop.class(), Class::Darwin);
    assert_eq!(laptop.platform().to_string(), "aarch64-darwin");
    assert_eq!(
        declaration.topology().hosts().get(laptop.name()),
        Some(&laptop.id())
    );
    let dev = declaration.host(&name("dev-3")).expect("the host");
    assert_eq!(dev.class(), Class::Nixos);
    assert_eq!(
        laptop.modules(),
        [
            "features/alt/alt.nix",
            "features/shell/tmux.nix",
            "features/shell/zsh",
            "settings/macbook-pro",
            "users/sam"
        ]
    );
    assert_eq!(laptop.packages(), dev.packages());
    let users: Vec<_> = laptop.users().iter().map(UserName::as_str).collect();
    assert_eq!(users, ["sam"]);
    let files: Vec<_> = laptop
        .files()
        .iter()
        .map(|file| {
            let directories: Vec<_> = file.directories.iter().map(|d| d.path.as_str()).collect();
            let Content::Source(source) = &file.content else {
                panic!("{} is a secret", file.destination);
            };
            (
                file.destination.as_str(),
                format!("{}:{}", file.owner, file.group),
                directories,
                source.as_str(),
            )
        })
        .collect();
    assert_eq!(
        files,
        [
            (
                "/Users/sam/.zshrc",
                "sam:staff".to_owned(),
                vec![],
                "features/shell/zsh/home/.zshrc"
            ),
            (
                "/etc/motd",
                "root:wheel".to_owned(),
                vec![],
                "settings/macbook-pro/root/etc/motd"
            ),
            (
                "/Users/sam/.config/git/config",
                "sam:staff".to_owned(),
                vec!["/Users/sam/.config", "/Users/sam/.config/git"],
                "users/sam/home/.config/git/config"
            ),
        ]
    );
    let credential = declaration
        .credential(&known_root(), laptop)
        .expect("a credential");
    assert_eq!(credential.seed().id(), laptop.id());
}

// A darwin host reads its secrets as a NixOS host does: each is rekeyed under its own seed, at
// its destination below `/Users`, owned in macOS's groups.
#[tokio::test]
async fn darwin_host_holds_its_secrets_rekeyed() {
    let dir = fixture_copy();
    rewrite(dir.path(), MANIFEST, |text| {
        let users = "users        = [\"sam\"],";
        assert!(text.contains(users), "{MANIFEST} holds {users}");
        text.replacen(users, "users        = [\"dyl\"],", 1)
    });
    let declaration = open(dir.path()).await.expect("the declaration");
    let laptop = declaration.host(&name("laptop")).expect("the host");
    let file = laptop
        .files()
        .iter()
        .find(|file| file.destination.as_str() == "/Users/dyl/.config/git/credentials")
        .expect("the secret");
    assert_eq!((file.owner.as_str(), file.group.as_str()), ("dyl", "staff"));
    let Content::Secret(secret) = &file.content else {
        panic!("expected a secret, found {:?}", file.content);
    };
    let [source, destination] = &secret.associated_data;
    let opened = known_root()
        .child(&name("dev"))
        .child(&name("laptop"))
        .open(&[source.as_bytes(), destination.as_bytes()], &secret.sealed)
        .expect("the laptop's secret opens");
    assert_eq!(*opened, *b"https://dyl:hunter2@github.com\n");
}

// A secret and a plain file of one destination on a darwin host are refused, as on a NixOS host.
#[tokio::test]
async fn darwin_host_refuses_two_sources_for_a_secrets_destination() {
    let dir = fixture_copy();
    fs::copy(
        dir.path()
            .join("settings/tuning/root/var/lib/secrets/token.secret"),
        dir.path().join("settings/macbook-pro/root/etc/motd.secret"),
    )
    .expect("a secret beside the plain file");
    let refused = open(dir.path()).await.expect_err("two sources");
    assert!(matches!(refused, Error::Declared(_)), "{refused:?}");
    assert_eq!(
        refused.to_string(),
        "host `laptop`: expected one source for `/etc/motd`, found \
         `settings/macbook-pro/root/etc/motd` and `settings/macbook-pro/root/etc/motd.secret`"
    );
}

// The directory value keeps hidden files, executable bits and links, and leaves out `.git` and
// what an ignore file excludes.
#[test]
fn directory_is_the_tree_less_what_ignore_files_exclude() {
    let dir = tempfile::tempdir().expect("a directory");
    let write = |relative: &str, contents: &str| {
        let path = dir.path().join(relative);
        fs::create_dir_all(path.parent().expect("a parent")).expect("directories");
        fs::write(path, contents).expect("a file");
    };
    write(".gitignore", "result\n");
    write("result", "a build\n");
    write("nested/.gitignore", "*.log\n");
    write("nested/run.log", "a log\n");
    write("nested/.hidden", "hidden\n");
    write("nested/run.sh", "#!/bin/sh\n");
    write(".git/config", "[core]\n");
    fs::set_permissions(
        dir.path().join("nested/run.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .expect("the mode");
    std::os::unix::fs::symlink("run.sh", dir.path().join("nested/link")).expect("a link");

    let regular = |contents: &str, executable| FileSystemObject::Regular {
        executable,
        contents: contents.as_bytes().to_vec(),
    };
    let expected = FileSystemObject::Directory(
        [
            (".gitignore".into(), regular("result\n", false)),
            (
                "nested".into(),
                FileSystemObject::Directory(
                    [
                        (".gitignore".into(), regular("*.log\n", false)),
                        (".hidden".into(), regular("hidden\n", false)),
                        (
                            "link".into(),
                            FileSystemObject::Symlink {
                                target: "run.sh".into(),
                            },
                        ),
                        ("run.sh".into(), regular("#!/bin/sh\n", true)),
                    ]
                    .into(),
                ),
            ),
        ]
        .into(),
    );
    assert_eq!(
        lock::directory(dir.path()).expect("the directory"),
        expected
    );
}

// The fixture's topology is its committed rendering, which reads back as itself, and names each
// role's hosts. `BLESS=1` rewrites it.
#[tokio::test]
async fn topology_is_the_known_answer() {
    let declaration = open(&fixture()).await.expect("the fixture");
    let topology = declaration.topology();
    let path = tests().join("topology.toml");
    let rendered = toml::to_string(topology).expect("the rendering");
    if std::env::var_os("BLESS").is_some() {
        fs::write(&path, &rendered).expect("blessing");
    }
    let committed = fs::read_to_string(&path).expect("the committed topology");
    assert_eq!(committed, rendered, "BLESS=1 rewrites {}", path.display());
    let read: protocol::Topology = toml::from_str(&committed).expect("the topology reads back");
    assert_eq!(&read, topology);

    let cluster = known_root().child(&name("dev"));
    let id = |host: &str| cluster.child(&name(host)).id();
    assert_eq!(
        topology
            .hosts()
            .iter()
            .map(|(name, id)| (name.as_str(), *id))
            .collect::<Vec<_>>(),
        [
            ("dev-3", id("dev-3")),
            ("dev-5", id("dev-5")),
            ("laptop", id("laptop")),
            ("local-server", id("local-server"))
        ]
    );
    let roles = topology.roles();
    assert_eq!(*roles.log(), name("laptop"));
    assert_eq!(
        *roles.object(),
        BTreeSet::from([name("laptop"), name("local-server")])
    );
    assert_eq!(
        roles.builder(),
        [name("laptop"), name("dev-3"), name("local-server")]
    );
}

// A secret that an ignore file excludes is no part of the declaration: it is never rekeyed, and
// no host manages it.
#[tokio::test]
async fn ignored_secret_is_never_rekeyed() {
    let dir = fixture_copy();
    fs::write(dir.path().join(".gitignore"), "credentials.secret\n").expect("an ignore file");
    let declaration = update(dir.path(), &Update::default(), &RefCell::default())
        .await
        .expect("the lock");
    for host in declaration.hosts() {
        assert!(
            host.files()
                .iter()
                .all(|file| !file.destination.as_str().ends_with("credentials")),
            "{}",
            host.name()
        );
    }
}

// A host's credential carries its cluster's id and the log's host's, and only the root the lock
// was authored under mints one.
#[tokio::test]
async fn credential_is_minted_under_the_lock_root() {
    let declaration = open(&fixture()).await.expect("the fixture");
    let root = known_root();
    let host = declaration.host(&name("dev-3")).expect("the host");
    let credential = declaration.credential(&root, host).expect("a credential");
    assert_eq!(credential.cluster(), declaration.id());
    let cluster = root.child(&name("dev"));
    assert_eq!(credential.seed().id(), cluster.child(&name("dev-3")).id());
    assert_eq!(credential.log(), cluster.child(&name("laptop")).id());
    let refusal = declaration
        .credential(&Seed::<Root>::generate(), host)
        .expect_err("another root");
    assert!(matches!(refusal, Error::Root { .. }), "{refusal}");
    let refusal = declaration
        .host(&name("ghost"))
        .expect_err("an undeclared host");
    assert!(matches!(refusal, Error::UnknownHost { .. }), "{refusal}");
}

// The first resolution pins the cluster's relay in cluster.lock, and every credential carries
// it. From then on a declaration that names another relay, or none, is refused, as one that names
// a relay is by a cluster.lock that pins none: each imaged host's credential holds the pinned one.
#[tokio::test]
async fn relay_is_pinned_by_the_first_resolution() {
    let declaration = open(&fixture()).await.expect("the fixture");
    let host = declaration.host(&name("dev-3")).expect("the host");
    let credential = declaration
        .credential(&known_root(), host)
        .expect("a credential");
    assert_eq!((declaration.relay(), credential.relay()), (None, None));

    let dir = fixture_copy();
    let manifest = fs::read_to_string(dir.path().join(MANIFEST)).expect("cluster.toml");
    let declare = |relay: Option<&str>| {
        let stated = relay.map_or_else(String::new, |relay| format!("\nrelay = \"{relay}\""));
        let version = "state-version = \"26.11\"";
        assert!(manifest.contains(version));
        let text = manifest.replacen(version, &format!("{version}{stated}"), 1);
        fs::write(dir.path().join(MANIFEST), text).expect("cluster.toml");
    };
    let lock = dir.path().join("clusters/dev/cluster.lock");
    let calls = RefCell::default();

    declare(Some("https://relay.example.org"));
    let refusal = open(dir.path()).await.expect_err("a relay added");
    assert!(matches!(refusal, Error::RelayMoved { .. }), "{refusal}");
    assert_eq!(
        chain(&refusal),
        "expected [cluster] relay to be absent, as cluster.lock pins it and each imaged host's \
         credential holds it, found `https://relay.example.org/`; moving the relay is not built"
    );

    fs::remove_file(&lock).expect("cluster.lock");
    let declaration = update(dir.path(), &Update::default(), &calls)
        .await
        .expect("the first resolution");
    let pinned = fs::read_to_string(&lock).expect("cluster.lock");
    assert!(
        pinned.contains("relay = \"https://relay.example.org/\""),
        "{pinned}"
    );
    let host = declaration.host(&name("dev-3")).expect("the host");
    let credential = declaration
        .credential(&known_root(), host)
        .expect("a credential");
    let relay = credential.relay().map(|relay| relay.as_str());
    assert_eq!(relay, Some("https://relay.example.org/"));
    assert_eq!(declaration.relay(), credential.relay());
    open(dir.path()).await.expect("the pinned relay");
    assert_eq!(fs::read_to_string(&lock).expect("cluster.lock"), pinned);

    for (relay, found) in [
        (
            Some("https://other.example.org"),
            "`https://other.example.org/`",
        ),
        (None, "none"),
    ] {
        declare(relay);
        let refusal = open(dir.path()).await.expect_err("a relay moved");
        assert_eq!(
            chain(&refusal),
            format!(
                "expected [cluster] relay to be `https://relay.example.org/`, as cluster.lock \
                 pins it and each imaged host's credential holds it, found {found}; moving the \
                 relay is not built"
            )
        );
        assert_eq!(fs::read_to_string(&lock).expect("cluster.lock"), pinned);
    }
}

/// Returns whether `host` boots its own image in a copy of the fixture whose `cluster.toml` has
/// `from` replaced by `to`, locked afresh.
async fn own_image(host: &str, from: &str, to: &str) -> bool {
    let dir = fixture_copy();
    fs::remove_file(dir.path().join(LOCKFILE)).expect("cluster.lock");
    rewrite(dir.path(), MANIFEST, |text| {
        assert!(text.contains(from), "cluster.toml states `{from}`");
        text.replacen(from, to, 1)
    });
    let declaration = update(dir.path(), &Update::default(), &RefCell::default())
        .await
        .expect("the edited fixture");
    declaration.boots_own_image(declaration.host(&name(host)).expect("the host"))
}

const OBJECT: &str = r#"object  = ["laptop", "local-server"]"#;
const BUILDER: &str = r#"builder = ["laptop", "dev-3", "local-server"]"#;

// The log's host, an object host and a builder of its own system boot their own images; a host
// built by another builder boots the base image.
#[tokio::test]
async fn new_machine_boots_its_own_image_when_no_host_could_build_or_serve_it() {
    for (host, own) in [("local-server", true), ("dev-3", true), ("dev-5", false)] {
        assert_eq!(own_image(host, OBJECT, OBJECT).await, own, "{host}");
    }
}

// Each condition alone gives the plain host its own image.
#[tokio::test]
async fn each_condition_alone_boots_the_host_its_own_image() {
    let log = (r#"log     = "laptop""#, r#"log     = "dev-5""#);
    let object = (OBJECT, r#"object  = ["laptop", "local-server", "dev-5"]"#);
    let builder = (
        BUILDER,
        r#"builder = ["laptop", "dev-5", "dev-3", "local-server"]"#,
    );
    for (from, to) in [log, object, builder] {
        assert!(own_image("dev-5", from, to).await, "{to}");
    }
}

/// The fixture's cluster with a host `cloud` on a Compute Engine instance named `cloud.012.dev`,
/// and the two accounts it needs, the Google account's token sealed under the known-answer root.
fn with_providers(dir: &Path) {
    let cluster = dir.join("clusters/dev");
    rewrite(dir, "clusters/dev/cluster.toml", |text| {
        text.replacen(
            "[darwin.hosts]",
            "[nixos.hosts.cloud]\narchitecture = \"x86_64\"\n\n\
             [nixos.hosts.cloud.instance.google]\nmachine-type = \"e2-micro\"\n\
             zone = \"us-west1-b\"\nboot-disk-size = 30\nhostname = \"cloud.012.dev\"\n\n\
             [darwin.hosts]",
            1,
        )
    });
    for (provider, text) in [
        ("google", "project = \"belmont-012\"\n"),
        ("cloudflare", "[zones.\"012.dev\"]\n"),
    ] {
        let path = cluster.join("providers").join(provider);
        fs::create_dir_all(&path).expect("the provider's directory");
        fs::write(path.join("dev.toml"), text).expect("the account");
    }
    let token: Secret = "clusters/dev/providers/google/dev.secret"
        .parse()
        .expect("a token's path");
    token
        .write(&known_root(), dir, b"{}")
        .expect("the sealed token");
}

// A cluster's accounts are read from its `providers/` directory with each token sealed, and a
// host's instance derives its resources; an instance on a darwin host, a file of another name and
// a token without its account are refused.
#[tokio::test]
async fn providers_are_read_from_the_clusters_directory() {
    let dir = fixture_copy();
    with_providers(dir.path());
    let declaration = open(dir.path()).await.expect("the declaration");
    let providers = declaration.providers();
    assert!(!providers.is_empty());
    let held = provision::Held::from([
        ((provision::Provider::Google, name("dev")), Ok(Vec::new())),
        (
            (provision::Provider::Cloudflare, name("dev")),
            Ok(Vec::new()),
        ),
    ]);
    let declared = providers
        .declared(&provision::Provisions::default(), &held, &BTreeSet::new())
        .expect("declared");
    let names: Vec<String> = declared.keys().map(ToString::to_string).collect();
    assert_eq!(
        names,
        [
            "google/dev/address/us-west1/belmont-dev-cloud",
            "google/dev/instance/belmont-dev-cloud",
            "google/dev/firewall/belmont-dev-cloud",
            "cloudflare/dev/dns_record/012.dev/A/cloud.012.dev",
        ]
    );

    let darwin = refused("an instance on a darwin host", |dir| {
        rewrite(dir, "clusters/dev/cluster.toml", |text| {
            format!(
                "{text}\n[darwin.hosts.mac]\narchitecture = \"aarch64\"\n\
                 instance.google = {{ machine-type = \"e2-micro\", zone = \"us-west1-b\", \
                 boot-disk-size = 30 }}\n"
            )
        });
    })
    .await;
    assert!(
        chain(&darwin).contains("expected an instance on a NixOS host alone"),
        "{}",
        chain(&darwin)
    );
    for (case, file) in [
        ("a file of another name", "notes.txt"),
        ("a token without its account", "other.secret"),
    ] {
        let refusal = refused(case, |dir| {
            with_providers(dir);
            fs::write(dir.join("clusters/dev/providers/google").join(file), b"").expect("the file");
        })
        .await;
        assert!(
            chain(&refusal).contains("<provider>/<account>.toml and <account>.secret"),
            "{case}: {}",
            chain(&refusal)
        );
    }
}
