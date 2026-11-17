//! The crate against a real tree, through its public surface. `tests/fixture/` is an infra
//! directory whose intakes, `cluster.lock` and sealed copies are what authoring writes under the
//! known-answer root, with the resolution stubbed. `BLESS=1` re-authors them.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use identity::{Name, Root, Seed};
use lock::placement::{Content, SealedCopy};
use lock::role::{Inputs, Role, TUNNEL};
use lock::{Declaration, Error, Home, Intake, Manifest, Pin, User};
use nix::{FileSystemObject, FlakeRef};

/// The known-answer root: the bytes 0 to 31, as identity's vectors use it.
const ROOT: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

/// The fixture's intakes and their plaintexts.
const INTAKES: [(&str, &[u8]); 3] = [
    (
        "settings/tuning/root/var/lib/secrets/token.secret",
        b"a token for every host\n",
    ),
    (
        "users/dyl/home/.config/git/credentials.secret",
        b"https://dyl:hunter2@github.com\n",
    ),
    (
        "clusters/dev/providers/cloudflare/token.secret",
        b"a cloudflare token\n",
    ),
];

/// The locked reference of each reference the fixture names, as the stubbed resolution answers it.
const RESOLUTIONS: [(&str, &str); 3] = [
    (
        "github:012-dev/belmont",
        "github:012-dev/belmont/8d70653a2305f76bba65abd233e9fd2c9d0a5519?narHash=sha256-xGE8dfzjbWHHBekBW4Vol8kArlK65oTCSG/bVNcyYDc%3D",
    ),
    (
        "github:NixOS/nixpkgs/nixos-unstable",
        "github:NixOS/nixpkgs/3ec636362e1816bc2f0888fa0fa2c69f1bc9e504?narHash=sha256-rZLrzrC6i%2BjnTAlvPZHogKDulY7WWDEv9hJeHieO7Zw%3D",
    ),
    (
        "github:012-dev/notes",
        "github:012-dev/notes/da67096a3b9bf56a91d16901293e51ba5b49a27e?narHash=sha256-Vy1rq5AaRuLzOxct8nz4T6wlgyUR7zLU309k9mBC768%3D",
    ),
];

const NIXPKGS: &str = "github:NixOS/nixpkgs/nixos-unstable";
const NOTES: &str = "github:012-dev/notes";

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

/// The home the fixture is locked from: `infra` in dyl's home.
fn home() -> Home {
    Home::new("dyl".to_owned().try_into().expect("a user"), "infra").expect("a home")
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
    text.ends_with(".secret")
        || text == "clusters/dev/cluster.lock"
        || text.starts_with("clusters/dev/secrets/")
}

/// A copy of the whole fixture.
fn fixture_copy() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a directory");
    copy(&fixture(), dir.path(), |_| true);
    dir
}

/// Locks the cluster in `dir` under the known-answer root, from dyl's home, recording each
/// reference the stubbed resolution resolves in `calls`.
async fn relock(dir: &Path, calls: &RefCell<Vec<String>>) -> lock::Result<Declaration> {
    Manifest::open(dir.join("clusters/dev"))?
        .lock(
            &known_root(),
            pinned("github:012-dev/belmont"),
            Some(home()),
            async |reference: &FlakeRef| {
                calls.borrow_mut().push(reference.to_string());
                Ok(pinned(&reference.to_string()))
            },
        )
        .await
}

// The committed intakes, lock and sealed copies are what authoring writes from the tree under the
// known-answer root, byte for byte, with every pin the caller lacks resolved once.
#[tokio::test]
async fn committed_fixture_is_what_authoring_writes() {
    let dir = tempfile::tempdir().expect("a directory");
    copy(&fixture(), dir.path(), |relative| !authored(relative));
    let root = known_root();
    for (source, plaintext) in INTAKES {
        source
            .parse::<Intake>()
            .expect("an intake's source")
            .write(&root, dir.path(), plaintext)
            .expect("an intake");
    }
    let calls = RefCell::default();
    relock(dir.path(), &calls).await.expect("the lock");
    assert_eq!(calls.into_inner(), [NIXPKGS, NOTES]);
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

// A second lock of an unchanged cluster keeps every pin and writes the same bytes.
#[tokio::test]
async fn relock_keeps_pins_and_writes_nothing_new() {
    let dir = fixture_copy();
    let before = authored_files(dir.path());
    let calls = RefCell::default();
    let declaration = relock(dir.path(), &calls).await.expect("the lock");
    assert_eq!(calls.into_inner(), Vec::<String>::new());
    assert_eq!(authored_files(dir.path()), before);
    let opened = Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
    assert_eq!(declaration, opened);
}

// Removing a pin's entry from cluster.lock resolves that pin again, and only that pin.
#[tokio::test]
async fn removed_pin_resolves_again_alone() {
    let dir = fixture_copy();
    let before = authored_files(dir.path());
    rewrite(dir.path(), LOCKFILE, |text| without_pin(&text, NOTES));
    let calls = RefCell::default();
    relock(dir.path(), &calls).await.expect("the lock");
    assert_eq!(calls.into_inner(), [NOTES]);
    assert_eq!(authored_files(dir.path()), before);
}

// A declaration is a function of the cluster's files: one cluster read from two places is one
// declaration, every host resolved alike.
#[test]
fn declaration_holds_no_path_of_the_reader() {
    let one = fixture_copy();
    let two = tempfile::tempdir().expect("a directory");
    copy(&fixture(), &two.path().join("elsewhere"), |_| true);
    let one = Declaration::open(one.path().join("clusters/dev")).expect("the first copy");
    let two =
        Declaration::open(two.path().join("elsewhere/clusters/dev")).expect("the second copy");
    assert_eq!(one, two);
}

const LOCKFILE: &str = "clusters/dev/cluster.lock";
const MANIFEST: &str = "clusters/dev/cluster.toml";

/// Returns `cluster.lock`'s text less the entry of the pin of `reference`.
fn without_pin(text: &str, reference: &str) -> String {
    let header = format!("[pins.\"{reference}\"]");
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
fn refused(case: &str, edit: impl FnOnce(&Path)) -> Error {
    let dir = fixture_copy();
    edit(dir.path());
    Declaration::open(dir.path().join("clusters/dev")).expect_err(case)
}

/// One edit to a copy of the fixture: what it breaks, the edit, the refusal it meets, and what the
/// refusal names.
type Case = (
    &'static str,
    Box<dyn FnOnce(&Path)>,
    fn(&Error) -> bool,
    &'static str,
);

/// Returns the case that removes the file at `relative`.
fn removed(
    case: &'static str,
    relative: &'static str,
    refuses: fn(&Error) -> bool,
    named: &'static str,
) -> Case {
    (
        case,
        Box::new(move |dir| fs::remove_file(dir.join(relative)).expect("the file")),
        refuses,
        named,
    )
}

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

fn coverage(error: &Error) -> bool {
    matches!(error, Error::Coverage(_))
}

fn missing_copy(error: &Error) -> bool {
    matches!(error, Error::MissingCopy { .. })
}

fn declared(error: &Error) -> bool {
    matches!(error, Error::Declared(_))
}

fn toml(error: &Error) -> bool {
    matches!(error, Error::Toml { .. })
}

/// The edits that leave a resolution uncovered or break the declaration's relations.
fn cases() -> Vec<Case> {
    vec![
        (
            "a host's id",
            Box::new(|dir| {
                rewrite(dir, LOCKFILE, |text| {
                    text.lines()
                        .filter(|line| !line.starts_with("dev-3 = "))
                        .map(|line| format!("{line}\n"))
                        .collect()
                });
            }),
            |error| matches!(error, Error::MissingId { .. }),
            "an id for host `dev-3`; run `belmont lock`",
        ),
        (
            "a pin",
            Box::new(|dir| rewrite(dir, LOCKFILE, |text| without_pin(&text, NIXPKGS))),
            coverage,
            "expected cluster.lock to pin `github:NixOS/nixpkgs/nixos-unstable`, as cluster.toml \
             names it; run `belmont lock`",
        ),
        edited(
            "the declared nixpkgs branch",
            MANIFEST,
            "nixos-unstable",
            "nixos-26.05",
            coverage,
            "expected cluster.lock to pin `github:NixOS/nixpkgs/nixos-26.05`",
        ),
        removed(
            "a sealed copy of an intake",
            "clusters/dev/secrets/dev-3/users/dyl/home/.config/git/credentials.secret",
            missing_copy,
            "secrets/dev-3/users/dyl/home/.config/git/credentials.secret, found none; run \
             `belmont lock`",
        ),
        removed(
            "a sealed copy of a home's key",
            "clusters/dev/secrets/dev-3/home/dyl",
            missing_copy,
            "secrets/dev-3/home/dyl, found none",
        ),
        removed(
            "a sealed copy of the tunnel's secret",
            "clusters/dev/secrets/local-server/provision/tunnel",
            missing_copy,
            "secrets/local-server/provision/tunnel, found none",
        ),
        removed(
            "a sealed copy of a provider's token",
            "clusters/dev/secrets/local-server/clusters/dev/providers/cloudflare/token.secret",
            missing_copy,
            "providers/cloudflare/token.secret, found none",
        ),
        (
            "a sealed copy that is no sealed bytes",
            Box::new(|dir| {
                // Version 1, then a length past the bytes that follow it.
                fs::write(
                    dir.join("clusters/dev/secrets/local-server/provision/tunnel"),
                    b"\x00plaintext",
                )
                .expect("the copy");
            }),
            |error| matches!(error, Error::Sealed { .. }),
            "secrets/local-server/provision/tunnel: expected sealed bytes",
        ),
        removed(
            "the lock",
            LOCKFILE,
            |error| matches!(error, Error::NoLock { .. }),
            "clusters/dev/cluster.lock, found none; run `belmont lock`",
        ),
        removed(
            "a provider's token",
            "clusters/dev/providers/cloudflare/token.secret",
            declared,
            "expected the token of provider `cloudflare` at \
             clusters/dev/providers/cloudflare/token.secret, found none",
        ),
        edited(
            "a role naming an undeclared host",
            MANIFEST,
            "object      = [\"local-server\", \"dev-3\"]",
            "object      = [\"local-server\", \"dev-4\"]",
            declared,
            "role `object` names host `dev-4`, which [nixos.hosts] does not declare",
        ),
        edited(
            "two hosts for the log",
            MANIFEST,
            "log         = \"local-server\"",
            "log         = [\"local-server\", \"dev-3\"]",
            toml,
            "invalid type: sequence, expected a string",
        ),
        edited(
            "an app naming an undeclared host",
            MANIFEST,
            "hosts  = [\"dev-3\", \"local-server\"]",
            "hosts  = [\"dev-3\", \"dev-4\"]",
            declared,
            "app `notes` names host `dev-4`, which [nixos.hosts] does not declare",
        ),
    ]
}

// Each resolution the lock covers and each relation the declaration holds is refused by name
// when it fails.
#[test]
fn declaration_refuses_each_uncovered_resolution_and_broken_relation() {
    for (case, edit, refuses, named) in cases() {
        let refusal = refused(case, edit);
        let said = chain(&refusal);
        assert!(refuses(&refusal), "{case}: {said}");
        assert!(said.contains(named), "{case}: {said}");
    }
    let refusal = refused("version 2", |dir| {
        rewrite(dir, LOCKFILE, |text| {
            text.replace("version = 1", "version = 2")
        });
    });
    assert_eq!(
        refusal.to_string(),
        "expected cluster.lock of version 1 or older, found version 2"
    );
}

// Authoring refuses a provider without its token before it writes anything.
#[tokio::test]
async fn lock_refuses_a_provider_without_its_token() {
    let dir = fixture_copy();
    let token = Path::new("clusters/dev/providers/cloudflare/token.secret");
    let before = authored_files(dir.path());
    fs::remove_file(dir.path().join(token)).expect("the token");
    let refusal = relock(dir.path(), &RefCell::default())
        .await
        .expect_err("a provider without its token");
    assert!(matches!(refusal, Error::Declared(_)), "{refusal}");
    let after: Vec<_> = before
        .into_iter()
        .filter(|(path, _)| path != token)
        .collect();
    assert_eq!(authored_files(dir.path()), after);
}

/// Every sealed copy the fixture's hosts receive, with the host and the plaintext it seals.
fn copies(declaration: &Declaration) -> Vec<(Name, SealedCopy, Vec<u8>)> {
    let cluster = known_root().child(&name("dev"));
    let intake = |source: &str| {
        INTAKES
            .iter()
            .find(|(intake, _)| *intake == source)
            .map(|(_, plaintext)| plaintext.to_vec())
            .expect("a known intake")
    };
    let key = |purpose: &str| cluster.derive_key(purpose).to_vec();
    let mut copies = Vec::new();
    for host in declaration.hosts() {
        let mut push = |copy: &SealedCopy, plaintext| {
            copies.push((host.name().clone(), copy.clone(), plaintext));
        };
        for file in host.files() {
            if let Content::Copy(copy) = &file.content {
                push(copy, intake(&copy.associated_data[0]));
            }
        }
        for user in host.users() {
            push(&user.home, key(&User::purpose(&user.name)));
        }
        if let Some(Inputs::Provisioner(provisioner)) = host.roles().get(&Role::Provisioner) {
            for token in provisioner.tokens.values() {
                push(token, intake(&token.associated_data[0]));
            }
            push(&provisioner.tunnel, key(TUNNEL));
        }
    }
    copies
}

// A sealed copy opens for its own host, with its own associated data, to its own plaintext, and
// for no other host.
#[test]
fn copy_opens_at_its_host_and_associated_data_alone() {
    let declaration = Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
    let cluster = known_root().child(&name("dev"));
    let copies = copies(&declaration);
    assert_eq!(copies.len(), 8, "{copies:?}");
    for (host, copy, plaintext) in &copies {
        let [source, destination] = &copy.associated_data;
        let associated_data = [source.as_bytes(), destination.as_bytes()];
        let opened = cluster
            .child(host)
            .open(&associated_data, &copy.sealed)
            .expect("its own copy opens");
        assert_eq!(*opened, *plaintext, "{host}: {source}");
        for other in ["dev-3", "local-server"].map(name) {
            if &other != host {
                let refused = cluster.child(&other).open(&associated_data, &copy.sealed);
                assert!(refused.is_err(), "{source} opened for {other}");
            }
        }
        let refused = cluster
            .child(host)
            .open(&[source.as_bytes(), b"/elsewhere"], &copy.sealed);
        assert!(refused.is_err(), "{source} opened at /elsewhere");
    }
}

// Each host holds its roles, its builder, its apps with their pins, and its users; a plain file in
// dyl's home links into the locked directory, and every other file is its store copy.
#[test]
fn hosts_resolve_their_roles_apps_and_links() {
    let declaration = Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
    let server = declaration.host(&name("local-server")).expect("the host");
    let dev = declaration.host(&name("dev-3")).expect("the host");
    let roles = |host: &lock::Host| host.roles().keys().copied().collect::<Vec<_>>();
    assert_eq!(
        roles(server),
        [Role::Log, Role::Provisioner, Role::Object, Role::Builder]
    );
    assert_eq!(roles(dev), [Role::Object, Role::Builder]);
    for host in [server, dev] {
        assert_eq!(declaration.builder(host), Some(host));
        let Some(Inputs::Builder(builder)) = host.roles().get(&Role::Builder) else {
            panic!("{} builds", host.name());
        };
        assert_eq!(builder.emulated_systems, BTreeSet::new());
    }
    let Some(Inputs::Provisioner(provisioner)) = server.roles().get(&Role::Provisioner) else {
        panic!("the server provisions");
    };
    assert_eq!(
        provisioner.tokens.keys().collect::<Vec<_>>(),
        [&name("cloudflare")]
    );

    assert_eq!(declaration.nixpkgs(), &pinned(NIXPKGS));
    assert_eq!(declaration.belmont(), &pinned("github:012-dev/belmont"));
    let apps = |host: &lock::Host| {
        host.apps()
            .iter()
            .map(|app| {
                (
                    app.name.to_string(),
                    app.source.clone(),
                    app.attribute.clone(),
                    app.domain.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let notes = ("notes".to_owned(), pinned(NOTES), None, None);
    let status = (
        "status".to_owned(),
        declaration.belmont().clone(),
        Some("status".to_owned()),
        Some("status.example.dev".to_owned()),
    );
    assert_eq!(apps(server), [notes.clone(), status]);
    assert_eq!(apps(dev), [notes]);
    for host in [server, dev] {
        let users: Vec<_> = host.users().iter().map(|user| user.name.as_str()).collect();
        assert_eq!(users, ["dyl"]);
    }

    let content = |host: &lock::Host, destination: &str| {
        host.files()
            .iter()
            .find(|file| file.destination == destination)
            .map(|file| file.content.clone())
            .expect("a placed file")
    };
    assert_eq!(
        content(dev, "/home/dyl/.config/git/config"),
        Content::Link("/home/dyl/infra/users/dyl/home/.config/git/config".into())
    );
    assert_eq!(
        content(dev, "/home/dyl/.zshrc"),
        Content::Link("/home/dyl/infra/features/shell/zsh/home/.zshrc".into())
    );
    assert_eq!(
        content(server, "/etc/issue"),
        Content::Source("settings/tuning/root/etc/issue".into())
    );
    assert!(matches!(
        content(dev, "/home/dyl/.config/git/credentials"),
        Content::Copy(_)
    ));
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

/// The cluster's operator endpoint ids, as the known-answer root derives them.
fn operators() -> Vec<identity::EndpointId> {
    known_root()
        .child(&name("dev"))
        .operator_keys()
        .map(|key| key.public())
        .to_vec()
}

// The fixture's topology is its committed rendering, which reads back as itself, and names each
// role's hosts, each app's hosts and domain, and the operator's endpoints. `BLESS=1` rewrites it.
#[test]
fn topology_is_the_known_answer() {
    let declaration = Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
    let topology = declaration.topology().expect("the topology");
    let path = tests().join("topology.toml");
    let rendered = toml::to_string(&topology).expect("the rendering");
    if std::env::var_os("BLESS").is_some() {
        fs::write(&path, &rendered).expect("blessing");
    }
    let committed = fs::read_to_string(&path).expect("the committed topology");
    assert_eq!(committed, rendered, "BLESS=1 rewrites {}", path.display());
    let read: protocol::Topology = toml::from_str(&committed).expect("the topology reads back");
    assert_eq!(read, topology);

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
            ("local-server", id("local-server"))
        ]
    );
    let roles = topology.roles();
    assert_eq!(roles.log, name("local-server"));
    assert_eq!(roles.provisioner, Some(name("local-server")));
    assert_eq!(
        roles.object,
        BTreeSet::from([name("dev-3"), name("local-server")])
    );
    assert_eq!(roles.builder, [name("local-server"), name("dev-3")]);
    let apps: Vec<_> = topology
        .apps()
        .iter()
        .map(|(name, app)| (name.as_str(), app.hosts.len(), app.domain.as_deref()))
        .collect();
    assert_eq!(
        apps,
        [
            ("notes", 2, None),
            ("status", 1, Some("status.example.dev"))
        ]
    );
    assert_eq!(
        topology.operators(),
        &operators().into_iter().collect::<BTreeSet<_>>()
    );
}

// An intake that an ignore file excludes is no part of the declaration: it is never sealed, and
// nothing places it.
#[tokio::test]
async fn ignored_intake_is_never_sealed() {
    let dir = fixture_copy();
    fs::write(dir.path().join(".gitignore"), "credentials.secret\n").expect("an ignore file");
    let declaration = relock(dir.path(), &RefCell::default())
        .await
        .expect("the lock");
    for host in declaration.hosts() {
        assert!(
            host.files()
                .iter()
                .all(|file| !file.destination.ends_with("credentials")),
            "{}",
            host.name()
        );
        let copy = dir.path().join(format!(
            "clusters/dev/secrets/{}/users/dyl/home/.config/git/credentials.secret",
            host.name()
        ));
        assert!(!copy.exists(), "{}", copy.display());
    }
}

// A host's credential carries its cluster's id, the log's host's, the object hosts' and the
// operator's endpoints, and only the root the lock was authored under mints one.
#[test]
fn credential_is_minted_under_the_lock_root() {
    let declaration = Declaration::open(fixture().join("clusters/dev")).expect("the fixture");
    let root = known_root();
    let host = declaration.host(&name("dev-3")).expect("the host");
    let credential = declaration.credential(&root, host).expect("a credential");
    assert_eq!(credential.cluster(), declaration.id());
    let cluster = root.child(&name("dev"));
    assert_eq!(credential.seed().id(), cluster.child(&name("dev-3")).id());
    let server = cluster.child(&name("local-server")).id();
    assert_eq!(credential.bootstrap().log, server);
    let mut object = vec![server, cluster.child(&name("dev-3")).id()];
    object.sort();
    assert_eq!(credential.bootstrap().object, object);
    assert_eq!(credential.bootstrap().operators, operators());
    let refusal = declaration
        .credential(&Seed::<Root>::generate(), host)
        .expect_err("another root");
    assert!(matches!(refusal, Error::Root { .. }), "{refusal}");
    let refusal = declaration
        .host(&name("ghost"))
        .expect_err("an undeclared host");
    assert!(matches!(refusal, Error::UnknownHost { .. }), "{refusal}");
}
