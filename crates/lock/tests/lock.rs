//! The crate against a real tree, through its public surface. `tests/fixture/` is an infra
//! directory whose secrets and `cluster.lock` are what authoring writes under the known-answer
//! root. `BLESS=1` re-authors them.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use identity::{Name, Root, Seed, UserName};
use lock::{Class, Declaration, Error, Secret, StateVersion};
use nix::FileSystemObject;
use protocol::Role;
use protocol::process::{Content, RekeyedSecret};

/// The known-answer root: the bytes 0 to 31, as identity's vectors use it.
const ROOT: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

/// The fixture's secrets and their plaintexts.
const SECRETS: [(&str, &[u8]); 2] = [
    (
        "hosts/nixos/dev-3/home/.config/token.secret",
        b"a token of dev-3\n",
    ),
    (
        "users/dyl/home/.config/git/credentials.secret",
        b"https://dyl:hunter2@github.com\n",
    ),
];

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
    Seed::read(&path).expect("the known-answer root")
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

/// Opens the cluster of the infra directory `dir` under the known-answer root.
fn open(dir: &Path) -> lock::Result<Declaration> {
    Declaration::open(dir.join("clusters/dev"), &known_root())
}

/// The state versions the fixture's hosts were first installed with: NixOS 26.11 and nix-darwin's
/// 6, as build evaluates them from the cluster's pinned inputs.
fn first(class: Class) -> StateVersion {
    match class {
        Class::Nixos => StateVersion::Release("26.11".to_owned()),
        Class::Darwin => StateVersion::Number(6),
    }
}

// The committed secrets and lock are what authoring writes from the tree under the known-answer
// root, byte for byte.
#[test]
fn committed_fixture_is_what_authoring_writes() {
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
    open(dir.path())
        .expect("the lock")
        .record(dir.path().join("clusters/dev"), first)
        .expect("the state versions");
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

// A second lock of an unchanged cluster writes the same bytes and resolves to the same
// declaration: every host's configuration, its rekeyed secrets included, is equal.
#[test]
fn locking_again_writes_nothing_new() {
    let dir = fixture_copy();
    let before = authored_files(dir.path());
    let declaration = open(dir.path()).expect("the lock");
    assert_eq!(authored_files(dir.path()), before);
    let again = open(dir.path()).expect("the lock");
    assert_eq!(declaration, again);
    assert!(!rekeyed(&declaration).is_empty());
}

// A declaration is a function of the cluster's files: one cluster read from two places is one
// declaration, every host resolved alike.
#[test]
fn declaration_holds_no_path_of_the_reader() {
    let one = fixture_copy();
    let two = tempfile::tempdir().expect("a directory");
    copy(&fixture(), &two.path().join("elsewhere"), |_| true);
    let one = open(one.path()).expect("the first copy");
    let two = open(&two.path().join("elsewhere")).expect("the second copy");
    assert_eq!(one, two);
}

const LOCKFILE: &str = "clusters/dev/cluster.lock";
const MANIFEST: &str = "clusters/dev/cluster.toml";
const OBJECT: &str = r#"object  = ["dev-3", "local-server"]"#;
const BUILDER: &str = r#"builder = ["dev-3", "local-server"]"#;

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
    open(dir.path()).expect_err(case)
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
                    dir.join("hosts/nixos/dev-3/home/.config/token.secret"),
                    b"\x00plaintext",
                )
                .expect("the secret");
            }),
            |error| matches!(error, Error::Sealed { .. }),
            "hosts/nixos/dev-3/home/.config/token.secret: expected sealed bytes",
        ),
        edited(
            "a role naming an undeclared host",
            MANIFEST,
            OBJECT,
            "object  = [\"dev-3\", \"dev-4\"]",
            declared,
            "role `object` names host `dev-4`, which [hosts] does not declare",
        ),
        edited(
            "a guest on a NixOS host",
            MANIFEST,
            "hypervisor = \"laptop\"",
            "hypervisor = \"local-server\"",
            declared,
            "host `dev-3`: expected its hypervisor to be a darwin host the cluster declares, \
             found `local-server`",
        ),
        edited(
            "a bundle no directory holds",
            MANIFEST,
            "modules    = [\"shell\"]",
            "modules    = [\"ghost\"]",
            |error| matches!(error, Error::Host { source, .. } if declared(source)),
            "host `dev-3`: expected a directory `modules/ghost`, found none",
        ),
        (
            "a host's directory below another class",
            Box::new(|dir| {
                fs::create_dir_all(dir.join("hosts/darwin/dev-3")).expect("a directory");
                fs::write(dir.join("hosts/darwin/dev-3/console.nix"), "{ }\n").expect("a fragment");
            }),
            declared,
            "found `hosts/darwin/dev-3`, and the darwin hosts declared are `laptop`",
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
            "a role on a darwin host",
            MANIFEST,
            BUILDER,
            "builder = [\"dev-3\", \"local-server\", \"laptop\"]",
            declared,
            "role `builder`: expected a NixOS host, found `laptop`, a darwin host, which holds no \
             role",
        ),
        edited(
            "two hosts for the log",
            MANIFEST,
            "log     = \"dev-3\"",
            "log     = [\"dev-3\", \"local-server\"]",
            toml,
            "invalid type: sequence, expected a string",
        ),
        edited(
            "the log on another host",
            MANIFEST,
            "log     = \"dev-3\"",
            "log     = \"local-server\"",
            |error| matches!(error, Error::LogMoved { .. }),
            "expected [roles] log to name `dev-3`, the log's host cluster.lock pins, found \
             `local-server`; moving the log to another host is not built",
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
#[test]
fn declaration_refuses_each_broken_relation() {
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
        "expected cluster.lock of version 1, found version 2; remove it to write it again"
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
#[test]
fn rekeyed_secret_opens_at_its_host_and_associated_data_alone() {
    let declaration = open(&fixture()).expect("the fixture");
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

// Each host holds its roles and its users; a plain file is its store copy, and a
// sealed file is the secret rekeyed for its host.
#[test]
fn hosts_resolve_their_roles_users_and_files() {
    let declaration = open(&fixture()).expect("the fixture");
    let server = declaration.host(&name("local-server")).expect("the host");
    let dev = declaration.host(&name("dev-3")).expect("the host");
    let roles = declaration.topology().roles();
    let laptop = declaration.host(&name("laptop")).expect("the host");
    let plain = declaration.host(&name("dev-5")).expect("the host");
    let held = |host: &lock::Host| roles.held(host.name()).collect::<Vec<_>>();
    assert!(held(laptop).is_empty());
    assert_eq!(held(server), [Role::Object, Role::Builder]);
    assert_eq!(held(dev), [Role::Log, Role::Object, Role::Builder]);
    assert!(held(plain).is_empty());
    let guest = dev.guest().expect("a guest");
    assert_eq!(
        (guest.hypervisor(), guest.memory(), guest.disk()),
        (&name("laptop"), 12 << 30, 64 << 30)
    );
    assert_eq!(
        guest.shares().collect::<Vec<_>>(),
        ["code", ".config/belmont"]
    );
    assert_eq!(dev.platform().to_string(), "aarch64-linux");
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

    let content = |host: &lock::Host, file: &str| {
        host.files()
            .iter()
            .find(|managed| managed.to_string() == file)
            .map(|file| file.content.clone())
            .expect("a managed file")
    };
    assert_eq!(
        content(dev, "~dyl/.config/git/config"),
        Content::Source("users/dyl/home/.config/git/config".into())
    );
    assert_eq!(
        content(dev, "~dyl/.zshrc"),
        Content::Source("modules/shell/zsh/home/.zshrc".into())
    );
    assert_eq!(
        content(server, "~dyl/.ssh/config"),
        Content::Source("hosts/default/ssh/home/.ssh/config".into())
    );
    assert!(matches!(
        content(dev, "~dyl/.config/token"),
        Content::Secret(_)
    ));
    assert!(matches!(
        content(dev, "~dyl/.config/git/credentials"),
        Content::Secret(_)
    ));
}

// A darwin host is no host of the cluster: the topology does not name it, and it holds no
// credential. It holds what its imports compose: `hosts/default`, `hosts/darwin`'s files,
// `hosts/darwin/laptop`, its bundles, a bundle as a NixOS host listing it holds, and its users,
// each file owned by the user that carries it.
#[test]
fn darwin_host_is_no_host_of_the_cluster() {
    let declaration = open(&fixture()).expect("the fixture");
    let laptop = declaration.host(&name("laptop")).expect("the host");
    assert_eq!(laptop.class(), Class::Darwin);
    assert_eq!(laptop.platform().to_string(), "aarch64-darwin");
    assert_eq!(declaration.topology().hosts().get(laptop.name()), None);
    let dev = declaration.host(&name("dev-3")).expect("the host");
    assert_eq!(dev.class(), Class::Nixos);
    assert_eq!(
        laptop.modules(),
        [
            "hosts/default/time.nix",
            "hosts/darwin/dock.nix",
            "hosts/darwin/laptop/default.nix",
            "modules/apps/alt",
            "modules/shell/tmux.nix",
            "modules/shell/zsh",
            "users/sam/default.nix",
            "users/dyl/default.nix"
        ]
    );
    assert_eq!(
        dev.modules(),
        [
            "hosts/default/time.nix",
            "hosts/nixos/firewall.nix",
            "hosts/nixos/openssh.nix",
            "hosts/nixos/tuning.nix",
            "hosts/nixos/dev-3/console.nix",
            "modules/shell/tmux.nix",
            "modules/shell/zsh",
            "users/dyl/default.nix"
        ]
    );
    let users: Vec<_> = laptop.users().iter().map(UserName::as_str).collect();
    assert_eq!(users, ["sam", "dyl"]);
    let files: Vec<_> = laptop
        .files()
        .iter()
        .map(|file| {
            let source = match &file.content {
                Content::Source(source) => source.as_str(),
                Content::Secret(secret) => secret.associated_data[0].as_str(),
            };
            (file.to_string(), source)
        })
        .collect();
    assert_eq!(
        files,
        [
            (
                "~sam/.ssh/config".to_owned(),
                "hosts/default/ssh/home/.ssh/config"
            ),
            (
                "~dyl/.ssh/config".to_owned(),
                "hosts/default/ssh/home/.ssh/config"
            ),
            (
                "~sam/.hushlogin".to_owned(),
                "hosts/darwin/laptop/home/.hushlogin"
            ),
            (
                "~dyl/.hushlogin".to_owned(),
                "hosts/darwin/laptop/home/.hushlogin"
            ),
            ("~sam/.zshrc".to_owned(), "modules/shell/zsh/home/.zshrc"),
            ("~dyl/.zshrc".to_owned(), "modules/shell/zsh/home/.zshrc"),
            (
                "~sam/.config/git/config".to_owned(),
                "users/sam/home/.config/git/config"
            ),
            (
                "~dyl/.config/git/config".to_owned(),
                "users/dyl/home/.config/git/config"
            ),
            (
                "~dyl/.config/git/credentials".to_owned(),
                "users/dyl/home/.config/git/credentials.secret"
            ),
        ]
    );
    let refused = declaration
        .credential(&known_root(), laptop)
        .expect_err("no credential");
    assert_eq!(
        refused.to_string(),
        "host `laptop` is a darwin host, which holds no credential"
    );
}

// A darwin host's secrets are rekeyed under its own seed, as a NixOS host's are, each owned by the
// user that carries it, for `belmont apply` on the Mac to open.
#[test]
fn darwin_host_holds_its_secrets_rekeyed() {
    let declaration = open(&fixture()).expect("the fixture");
    let laptop = declaration.host(&name("laptop")).expect("the host");
    let file = laptop
        .files()
        .iter()
        .find(|file| file.to_string() == "~dyl/.config/git/credentials")
        .expect("the secret");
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
#[test]
fn darwin_host_refuses_two_sources_for_a_secrets_destination() {
    let dir = fixture_copy();
    fs::copy(
        dir.path()
            .join("hosts/nixos/dev-3/home/.config/token.secret"),
        dir.path()
            .join("hosts/darwin/laptop/home/.hushlogin.secret"),
    )
    .expect("a secret beside the plain file");
    let refused = open(dir.path()).expect_err("two sources");
    assert!(matches!(refused, Error::Declared(_)), "{refused:?}");
    assert_eq!(
        refused.to_string(),
        "host `laptop`: expected one source for `~sam/.hushlogin`, found \
         `hosts/darwin/laptop/home/.hushlogin` and \
         `hosts/darwin/laptop/home/.hushlogin.secret`"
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
#[test]
fn topology_is_the_known_answer() {
    let declaration = open(&fixture()).expect("the fixture");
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
            ("local-server", id("local-server"))
        ]
    );
    let roles = topology.roles();
    assert_eq!(*roles.log(), name("dev-3"));
    assert_eq!(
        *roles.object(),
        BTreeSet::from([name("dev-3"), name("local-server")])
    );
    assert_eq!(roles.builder(), [name("dev-3"), name("local-server")]);
}

// A secret that an ignore file excludes is no part of the declaration: it is never rekeyed, and
// no host manages it.
#[test]
fn ignored_secret_is_never_rekeyed() {
    let dir = fixture_copy();
    fs::write(dir.path().join(".gitignore"), "credentials.secret\n").expect("an ignore file");
    let declaration = open(dir.path()).expect("the lock");
    for host in declaration.hosts() {
        assert!(
            host.files()
                .iter()
                .all(|file| !file.path.as_str().ends_with("credentials")),
            "{}",
            host.name()
        );
    }
}

// A host's credential carries its cluster's id and the log's host's, and only the root the lock
// was authored under mints one.
#[test]
fn credential_is_minted_under_the_lock_root() {
    let declaration = open(&fixture()).expect("the fixture");
    let root = known_root();
    let host = declaration.host(&name("dev-3")).expect("the host");
    let credential = declaration.credential(&root, host).expect("a credential");
    assert_eq!(credential.cluster(), declaration.id());
    let cluster = root.child(&name("dev"));
    assert_eq!(credential.seed().id(), cluster.child(&name("dev-3")).id());
    assert_eq!(credential.log(), cluster.child(&name("dev-3")).id());
    let refusal = declaration
        .credential(&Seed::<Root>::generate(), host)
        .expect_err("another root");
    assert!(matches!(refusal, Error::Root { .. }), "{refusal}");
    let refusal = declaration
        .host(&name("ghost"))
        .expect_err("an undeclared host");
    assert!(matches!(refusal, Error::UnknownHost { .. }), "{refusal}");
}

// The first lock pins the cluster's relay in cluster.lock, and every credential carries
// it. From then on a declaration that names another relay, or none, is refused, as one that names
// a relay is by a cluster.lock that pins none: each imaged host's credential holds the pinned one.
#[test]
fn relay_is_pinned_by_the_first_resolution() {
    let declaration = open(&fixture()).expect("the fixture");
    let host = declaration.host(&name("dev-3")).expect("the host");
    let credential = declaration
        .credential(&known_root(), host)
        .expect("a credential");
    assert_eq!((declaration.relay(), credential.relay()), (None, None));

    let dir = fixture_copy();
    let manifest = fs::read_to_string(dir.path().join(MANIFEST)).expect("cluster.toml");
    let declare = |relay: Option<&str>| {
        let stated = relay.map_or_else(String::new, |relay| format!("\nrelay = \"{relay}\""));
        let belmont = "belmont    = \"github:012-dev/belmont\"";
        assert!(manifest.contains(belmont));
        let text = manifest.replacen(belmont, &format!("{belmont}{stated}"), 1);
        fs::write(dir.path().join(MANIFEST), text).expect("cluster.toml");
    };
    let lock = dir.path().join("clusters/dev/cluster.lock");

    declare(Some("https://relay.example.org"));
    let refusal = open(dir.path()).expect_err("a relay added");
    assert!(matches!(refusal, Error::RelayMoved { .. }), "{refusal}");
    assert_eq!(
        chain(&refusal),
        "expected [cluster] relay to be absent, as cluster.lock pins it and each imaged host's \
         credential holds it, found `https://relay.example.org/`; moving the relay is not built"
    );

    fs::remove_file(&lock).expect("cluster.lock");
    let declaration = open(dir.path()).expect("the first lock");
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
    open(dir.path()).expect("the pinned relay");
    assert_eq!(fs::read_to_string(&lock).expect("cluster.lock"), pinned);

    for (relay, found) in [
        (
            Some("https://other.example.org"),
            "`https://other.example.org/`",
        ),
        (None, "none"),
    ] {
        declare(relay);
        let refusal = open(dir.path()).expect_err("a relay moved");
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

/// The fixture's cluster with a host `cloud` on a Compute Engine instance named `cloud.012.dev`,
/// and the two accounts it needs at the infra directory's root, the Google project `dev` and the
/// Cloudflare zone `012.dev`, with Google's token sealed under the known-answer root.
fn with_providers(dir: &Path) {
    let providers = dir.join("providers");
    rewrite(dir, "clusters/dev/cluster.toml", |text| {
        format!(
            "{text}\n[hosts.cloud]\nsystem = \"x86_64-linux\"\n\n\
             [hosts.cloud.instance.google]\nmachine-type = \"e2-micro\"\n\
             zone = \"us-west1-b\"\nboot-disk-size = 30\nhostname = \"cloud.012.dev\"\n"
        )
    });
    for (account, text) in [
        ("google/dev", "project = \"belmont-012\"\n"),
        ("cloudflare/012.dev", ""),
    ] {
        let path = providers.join(account);
        fs::create_dir_all(&path).expect("the account's directory");
        fs::write(path.join("default.toml"), text).expect("the account's settings");
    }
    let token: Secret = "providers/google/token.secret"
        .parse()
        .expect("a token's path");
    token
        .write(&known_root(), dir, b"{}")
        .expect("the sealed token");
}

// The accounts are read from the `providers/` tree at the infra directory's root beside each
// provider's sealed token, and a host's instance derives its resources; an instance on a darwin
// host, a file under a provider other than its token, an account without `default.toml`, a file
// of an account other than TOML, and a `providers/` directory within the cluster's are refused.
#[test]
fn providers_are_read_from_the_infra_directorys_root() {
    let dir = fixture_copy();
    with_providers(dir.path());
    let declaration = open(dir.path()).expect("the declaration");
    let providers = declaration.providers();
    assert!(!providers.is_empty());
    let declared = providers.declared(&BTreeSet::new()).expect("declared");
    let names: Vec<String> = declared.keys().map(ToString::to_string).collect();
    assert_eq!(
        names,
        [
            "cloudflare/012.dev/dns_record/A/cloud.012.dev",
            "google/dev/address/us-west1/belmont-dev-cloud",
            "google/dev/instance/belmont-dev-cloud",
            "google/dev/firewall/belmont-dev-cloud",
        ]
    );

    let darwin = refused("an instance on a darwin host", |dir| {
        rewrite(dir, "clusters/dev/cluster.toml", |text| {
            format!(
                "{text}\n[hosts.mac]\nsystem = \"aarch64-darwin\"\n\
                 instance.google = {{ machine-type = \"e2-micro\", zone = \"us-west1-b\", \
                 boot-disk-size = 30 }}\n"
            )
        });
    });
    assert!(
        chain(&darwin).contains("expected an instance on a NixOS host alone"),
        "{}",
        chain(&darwin)
    );
    for (case, file) in [
        ("a file under a provider", "google/notes.txt"),
        ("a token of an account", "google/dev.secret"),
        ("a token inside an account", "google/dev/token.secret"),
        (
            "a file of an account other than TOML",
            "google/dev/notes.txt",
        ),
        (
            "an account without default.toml",
            "github/012-dev/website.toml",
        ),
    ] {
        let refusal = refused(case, |dir| {
            with_providers(dir);
            let path = dir.join("providers").join(file);
            fs::create_dir_all(path.parent().expect("a parent")).expect("the directory");
            fs::write(path, b"").expect("the file");
        });
        assert!(
            chain(&refusal)
                .contains("<provider>/token.secret and <provider>/<account>/default.toml"),
            "{case}: {}",
            chain(&refusal)
        );
    }

    let stray = refused("a providers directory within the cluster's", |dir| {
        with_providers(dir);
        let path = dir.join("clusters/dev/providers/google/dev");
        fs::create_dir_all(&path).expect("the account's directory");
        fs::write(path.join("default.toml"), "project = \"belmont-012\"\n").expect("the file");
    });
    assert_eq!(
        chain(&stray),
        "expected the provider accounts at providers/, the infra directory's root, which every \
         cluster shares, found clusters/dev/providers/"
    );
}

// Each account's client opens with its provider's token, sealed under the root at its path: a
// Cloudflare token opens into a client, and a Google token that is no service account's key is
// refused by Google's reader. An account whose provider's token is missing holds why, naming the
// token to seal.
#[tokio::test(flavor = "multi_thread")]
async fn accounts_open_with_their_providers_token() {
    let dir = fixture_copy();
    with_providers(dir.path());
    let unopened = |dir: &Path| {
        let declaration = open(dir).expect("the declaration");
        #[expect(clippy::disallowed_methods, reason = "the test opens the accounts")]
        let accounts = declaration.accounts(&known_root());
        accounts
            .unopened()
            .map(|(provider, account, why)| (provider, account.to_owned(), why.to_owned()))
            .collect::<Vec<_>>()
    };
    let seal = |path: &str, plaintext: &[u8]| {
        let token: Secret = path.parse().expect("a token's path");
        token
            .write(&known_root(), dir.path(), plaintext)
            .expect("the sealed token");
    };
    let google = "providers/google/token.secret";
    let cloudflare = "providers/cloudflare/token.secret";
    seal(google, b"not a key");
    let not_a_key = (
        provision::Provider::Google,
        String::from("dev"),
        String::from("reading the google token: expected a service account's key as JSON"),
    );
    let missing = (
        provision::Provider::Cloudflare,
        String::from("012.dev"),
        format!(
            "expected the secret {cloudflare}, found none; seal it with `belmont secret {cloudflare}`"
        ),
    );
    assert_eq!(unopened(dir.path()), [not_a_key.clone(), missing]);
    seal(cloudflare, b"a cloudflare token\n");
    assert_eq!(unopened(dir.path()), [not_a_key]);

    let refusal = refused("a token of no provider's", |dir| {
        with_providers(dir);
        let token: Secret = "providers/aws/token.secret"
            .parse()
            .expect("a token's path");
        token
            .write(&known_root(), dir, b"{}")
            .expect("the sealed token");
    });
    assert_eq!(
        chain(&refusal),
        "expected each directory of providers/ to name a provider belmont provisions, found \
         `aws`"
    );
}

// A host's state version is recorded the first time it is locked and kept: recording again with
// newer releases changes nothing. A host removed from the declaration leaves cluster.lock, and
// declared again it is a new host, recorded with the release of then.
#[test]
fn state_version_is_recorded_once_per_host() {
    let dir = fixture_copy();
    let cluster = dir.path().join("clusters/dev");
    let lock = dir.path().join(LOCKFILE);
    let committed = fs::read_to_string(&lock).expect("cluster.lock");
    let newer = |class| match class {
        Class::Nixos => StateVersion::Release("27.05".to_owned()),
        Class::Darwin => StateVersion::Number(7),
    };
    let declaration = open(dir.path()).expect("the fixture");
    let dev_5 = declaration.host(&name("dev-5")).expect("the host");
    assert_eq!(declaration.state_version(dev_5), Some(&first(Class::Nixos)));
    let recorded = declaration
        .record(&cluster, newer)
        .expect("the state versions");
    let laptop = declaration.host(&name("laptop")).expect("the host");
    assert_eq!(recorded[laptop.name()], StateVersion::Number(6));
    assert_eq!(fs::read_to_string(&lock).expect("cluster.lock"), committed);

    let host = "\n[hosts.dev-5]\nsystem = \"aarch64-linux\"\n";
    rewrite(dir.path(), MANIFEST, |text| {
        assert!(text.contains(host));
        text.replacen(host, "\n", 1)
    });
    let declaration = open(dir.path()).expect("dev-5 removed");
    let removed = fs::read_to_string(&lock).expect("cluster.lock");
    assert!(!removed.contains("[hosts.dev-5]"), "{removed}");
    assert_eq!(
        declaration
            .record(&cluster, newer)
            .expect("the state versions")
            .len(),
        3
    );

    rewrite(dir.path(), MANIFEST, |text| format!("{text}{host}"));
    let declaration = open(dir.path()).expect("dev-5 declared again");
    let dev_5 = declaration.host(&name("dev-5")).expect("the host");
    assert_eq!(declaration.state_version(dev_5), None);
    let recorded = declaration
        .record(&cluster, newer)
        .expect("the state versions");
    let expected: BTreeMap<Name, StateVersion> = [
        ("dev-3", first(Class::Nixos)),
        ("dev-5", newer(Class::Nixos)),
        ("laptop", first(Class::Darwin)),
        ("local-server", first(Class::Nixos)),
    ]
    .into_iter()
    .map(|(host, version)| (name(host), version))
    .collect();
    assert_eq!(recorded, expected);
    let written = fs::read_to_string(&lock).expect("cluster.lock");
    assert!(
        written.contains("[hosts.dev-5]\nstate-version = \"27.05\"\n"),
        "{written}"
    );
    let again = open(dir.path()).expect("the recorded lock");
    assert_eq!(again.state_version(dev_5), Some(&newer(Class::Nixos)));
}
