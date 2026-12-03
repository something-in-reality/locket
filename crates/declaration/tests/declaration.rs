//! The crate against a real tree, through its public surface. `tests/fixture/` is a declaration
//! whose secrets are what authoring writes under the known-answer root. `BLESS=1` re-authors
//! them.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use declaration::{
    AppName, Class, Error, Hosts, Locket, Machine, Membership, Secret, StateVersion,
};
use expect_test::expect;
use identity::{Name, Root, Seed, UserName};
use nix::FileSystemObject;
use protocol::Role;
use protocol::process::{RekeyedSecret, SecretName};
use provision::Requirements;
use provision::dns::Records;

/// The known-answer root: the bytes 0 to 31, as identity's vectors use it.
const ROOT: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

/// The fixture's secrets and their plaintexts.
const SECRETS: [(&str, &[u8]); 3] = [
    (
        "modules/shell/zsh/secrets/api-token.secret",
        b"an api token\n",
    ),
    (
        "users/dyl/secrets/git-credentials.secret",
        b"https://dyl:hunter2@github.com\n",
    ),
    (
        "modules/dev-3/relay/secrets/relay-key.secret",
        b"a relay key\n",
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

/// Returns `error` as the terminal shows it: its chain, then its help on a line of its own.
fn render(error: &Error) -> String {
    match error.help() {
        Some(help) => format!("{}\n  help: {help}", chain(error)),
        None => chain(error),
    }
}

/// Copies every file below `from` into `to` that `keep` accepts, by declaration-relative path.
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

/// Returns each file below `root` that authoring writes, by declaration-relative path, with its
/// bytes.
fn authored_files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    files(root)
        .into_iter()
        .filter_map(|path| {
            let relative = path.strip_prefix(root).expect("below the root").to_owned();
            authored(&relative).then(|| (relative, fs::read(&path).expect("a file")))
        })
        .collect()
}

/// Whether a declaration-relative path is something authoring writes.
fn authored(relative: &Path) -> bool {
    relative.to_string_lossy().ends_with(".secret")
}

/// A copy of the whole fixture.
fn fixture_copy() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a directory");
    copy(&fixture(), dir.path(), |_| true);
    dir
}

/// Opens the locket of the declaration `dir` under the known-answer root.
fn open(dir: &Path) -> declaration::Result<Locket> {
    Locket::open(dir.join(MANIFEST), &known_root())
}

/// Makes the fixture's authored files exactly `written`, as other tests copy it: each file is
/// replaced by a rename from beside the fixture, and a file authoring no longer writes is removed,
/// so a concurrent copy reads every file whole and finds every listed file.
fn bless(written: &[(PathBuf, Vec<u8>)]) {
    for (relative, bytes) in written {
        let target = fixture().join(relative);
        fs::create_dir_all(target.parent().expect("a directory")).expect("directories");
        let mut staged = tempfile::NamedTempFile::new_in(tests()).expect("a staged file");
        std::io::Write::write_all(&mut staged, bytes).expect("the staged bytes");
        staged.persist(&target).expect("the authored file");
    }
    let kept: BTreeSet<&PathBuf> = written.iter().map(|(relative, _)| relative).collect();
    for (relative, _) in authored_files(&fixture()) {
        if !kept.contains(&relative) {
            fs::remove_file(fixture().join(relative)).expect("a stale authored file");
        }
    }
}

// The committed secrets are what authoring writes from the tree under the known-answer root, byte
// for byte.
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
    let written = authored_files(dir.path());
    if std::env::var_os("BLESS").is_some() {
        bless(&written);
    }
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

// A second reading of an unchanged locket writes nothing and resolves to the same declaration:
// every host's configuration, its rekeyed secrets included, is equal.
#[test]
fn reading_again_writes_nothing_new() {
    let dir = fixture_copy();
    let before = files(dir.path());
    let declaration = open(dir.path()).expect("the declaration");
    assert_eq!(files(dir.path()), before);
    let again = open(dir.path()).expect("the declaration");
    assert_eq!(declaration, again);
    assert!(!rekeyed(&declaration).is_empty());
}

// A declaration is a function of the locket's files: one locket read from two places is one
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

const MANIFEST: &str = "chain/dev.toml";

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

/// One edit to a copy of the fixture: what it breaks, the edit, and the refusal it meets.
type Case = (&'static str, Box<dyn FnOnce(&Path)>, fn(&Error) -> bool);

/// Returns the case that replaces `from` with `to` in the file at `relative`.
fn edited(
    case: &'static str,
    relative: &'static str,
    from: &'static str,
    to: &'static str,
    refuses: fn(&Error) -> bool,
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
    )
}

fn declared(error: &Error) -> bool {
    matches!(error, Error::Declared { .. })
}

/// The edits that break the declaration's relations, its secrets, or its resolutions.
fn cases() -> Vec<Case> {
    vec![
        (
            "a secret that is no sealed bytes",
            Box::new(|dir| {
                // Version 1, then a length past the bytes that follow it.
                fs::write(
                    dir.join("modules/dev-3/relay/secrets/relay-key.secret"),
                    b"\x00plaintext",
                )
                .expect("the secret");
            }),
            |error| matches!(error, Error::Sealed { .. }),
        ),
        (
            "a sealed file in a home tree",
            Box::new(|dir| {
                fs::copy(
                    dir.join("modules/dev-3/relay/secrets/relay-key.secret"),
                    dir.join("users/dyl/home/.netrc.secret"),
                )
                .expect("the secret");
            }),
            |error| matches!(error, Error::Host { source, .. } if declared(source)),
        ),
        (
            "a sealed file that is no secret's",
            Box::new(|dir| {
                fs::copy(
                    dir.join("modules/dev-3/relay/secrets/relay-key.secret"),
                    dir.join("modules/dev-3/relay/secrets/Relay.secret"),
                )
                .expect("the file");
            }),
            declared,
        ),
        (
            "a secret of one name in two parts of one module",
            Box::new(|dir| {
                let part = dir.join("modules/dev-3/relay-2");
                fs::create_dir_all(part.join("secrets")).expect("the directory");
                fs::write(part.join("default.nix"), "{ }\n").expect("the part");
                fs::copy(
                    dir.join("modules/dev-3/relay/secrets/relay-key.secret"),
                    part.join("secrets/relay-key.secret"),
                )
                .expect("the file");
            }),
            declared,
        ),
        edited(
            "a guest on a NixOS host",
            MANIFEST,
            "hypervisor = \"laptop\"",
            "hypervisor = \"local-server\"",
            declared,
        ),
        edited(
            "a module no directory holds",
            MANIFEST,
            "modules       = [\"default\", \"nixos\", \"dev-3\", \"shell\"]",
            "modules       = [\"default\", \"nixos\", \"dev-3\", \"ghost\"]",
            |error| matches!(error, Error::Host { source, .. } if declared(source)),
        ),
        edited(
            "a module the locket lists that does not exist",
            MANIFEST,
            "state-version = { nixos",
            "modules = [\"ghost\"]\nstate-version = { nixos",
            declared,
        ),
        edited(
            "a module the locket lists twice",
            MANIFEST,
            "state-version = { nixos",
            "modules = [\"shell\", \"shell\"]\nstate-version = { nixos",
            declared,
        ),
    ]
}

// Each relation the declaration holds is refused when it fails, as the variant that carries it,
// and the refusals read as the snapshot shows.
#[test]
fn declaration_refuses_each_broken_relation() {
    let mut rendered = String::new();
    for (case, edit, refuses) in cases() {
        let refusal = refused(case, edit);
        let said = chain(&refusal);
        assert!(refuses(&refusal), "{case}: {said}");
        rendered.push_str(&format!("{case}: {said}\n"));
    }
    expect![[r#"
        a secret that is no sealed bytes: failed to read sealed file `modules/dev-3/relay/secrets/relay-key.secret`: failed to decode sealed bytes: Hit the end of buffer, expected more data
        a sealed file in a home tree: host `dev-3`: unsupported `users/dyl/home/.netrc.secret`: a `home/` tree holds plain files alone; seal the secret as `users/dyl/secrets/<name>.secret` and set `locket.secrets.<name>.path = ".netrc"`
        a sealed file that is no secret's: unsupported sealed file `modules/dev-3/relay/secrets/Relay.secret`: a secret is a module's own secret, held by one of its parts, `modules/<module>/<part>/secrets/<name>.secret`, a user's, `users/<user>/secrets/<name>.secret`, or a provider's token, `accounts/<provider>/token.secret`
        a secret of one name in two parts of one module: duplicate secret `relay-key` of `modules/dev-3`: `modules/dev-3/relay-2/secrets/relay-key.secret` and `modules/dev-3/relay/secrets/relay-key.secret`
        a guest on a NixOS host: invalid hypervisor `local-server` of host `dev-3`: not a declared Mac
        a module no directory holds: host `dev-3`: unknown module `ghost`
        a module the locket lists that does not exist: unknown module `ghost`
        a module the locket lists twice: duplicate `shell` in `[locket] modules`
    "#]].assert_eq(&rendered);
}

/// Every secret rekeyed for each of the fixture's hosts, with the host and the plaintext it
/// seals.
fn rekeyed(declaration: &Locket) -> Vec<(Name, RekeyedSecret, Vec<u8>)> {
    let plaintext = |source: &str| {
        SECRETS
            .iter()
            .find(|(secret, _)| *secret == source)
            .map(|(_, plaintext)| plaintext.to_vec())
            .expect("a known secret")
    };
    let mut rekeyed = Vec::new();
    for host in declaration.hosts() {
        let readable = host.secrets();
        let users = readable.users.values().flat_map(|secrets| secrets.values());
        for secret in readable.services.values().chain(users) {
            let plaintext = plaintext(&secret.associated_data[0]);
            rekeyed.push((host.name().clone(), secret.clone(), plaintext));
        }
    }
    rekeyed
}

// A rekeyed secret opens for its own host, with its own associated data, to its own plaintext,
// and for no other host.
#[test]
fn rekeyed_secret_opens_at_its_host_and_associated_data_alone() {
    let declaration = open(&fixture()).expect("the fixture");
    let locket = known_root().child(&name("dev"));
    let rekeyed = rekeyed(&declaration);
    assert_eq!(rekeyed.len(), 10, "{rekeyed:?}");
    for (host, secret, plaintext) in &rekeyed {
        let [source, destination] = &secret.associated_data;
        let associated_data = [source.as_bytes(), destination.as_bytes()];
        let opened = locket
            .child(host)
            .open(&associated_data, &secret.sealed)
            .expect("its own secret opens");
        assert_eq!(*opened, *plaintext, "{host}: {source}");
        for other in ["dev-3", "local-server", "laptop"].map(name) {
            if &other != host {
                let refused = locket.child(&other).open(&associated_data, &secret.sealed);
                assert!(refused.is_err(), "{source} opened for {other}");
            }
        }
        let refused = locket
            .child(host)
            .open(&[source.as_bytes(), b"/elsewhere"], &secret.sealed);
        assert!(refused.is_err(), "{source} opened at /elsewhere");
    }
}

// Each host holds its roles, its users, its managed files, each by its source, and the secrets
// it may read: its modules' own, and its users' own and its modules'.
#[test]
fn hosts_resolve_their_roles_users_and_files() {
    let declaration = open(&fixture()).expect("the fixture");
    let server = declaration.host(&name("local-server")).expect("the host");
    let dev = declaration.host(&name("dev-3")).expect("the host");
    let roles = declaration.topology().roles();
    let laptop = declaration.host(&name("laptop")).expect("the host");
    let plain = declaration.host(&name("dev-5")).expect("the host");
    let held = |host: &declaration::Host| roles.held(host.name()).collect::<Vec<_>>();
    assert!(held(laptop).is_empty());
    assert_eq!(held(server), [Role::Object, Role::Builder]);
    assert_eq!(held(dev), [Role::Log, Role::Object, Role::Builder]);
    assert!(held(plain).is_empty());
    let Machine::Guest(guest) = dev.machine() else {
        panic!("a guest");
    };
    assert_eq!(
        (guest.hypervisor(), guest.memory(), guest.disk()),
        (&name("laptop"), 12 << 30, 64 << 30)
    );
    assert_eq!(
        guest.shares().collect::<Vec<_>>(),
        ["code", ".config/locket"]
    );
    assert_eq!(dev.platform().to_string(), "aarch64-linux");
    let guests: Vec<_> = declaration
        .guests(laptop)
        .map(declaration::Host::name)
        .collect();
    assert_eq!(guests, [&name("dev-3")]);
    assert_eq!(declaration.guests(dev).count(), 0);
    assert_eq!(
        declaration.hypervisor(dev).map(declaration::Host::name),
        Some(&name("laptop"))
    );
    assert!(declaration.hypervisor(laptop).is_none());
    for host in [server, dev] {
        let users: Vec<_> = host.users().iter().map(UserName::as_str).collect();
        assert_eq!(users, ["dyl"]);
    }
    let readable = |host: &declaration::Host| {
        let secrets = host.secrets();
        let named = |secrets: &BTreeMap<SecretName, RekeyedSecret>| {
            secrets
                .iter()
                .map(|(name, secret)| format!("{name} {}", secret.associated_data.join(" ")))
                .collect::<Vec<_>>()
        };
        let users = secrets
            .users
            .iter()
            .map(|(user, secrets)| (user.to_string(), named(secrets)))
            .collect::<Vec<_>>();
        (named(&secrets.services), users)
    };
    let api = "api-token modules/shell/zsh/secrets/api-token.secret";
    let git = "users/dyl/secrets/git-credentials.secret";
    let relay = "relay-key modules/dev-3/relay/secrets/relay-key.secret";
    assert_eq!(
        readable(laptop),
        (
            vec![format!("{api} api-token")],
            vec![
                (
                    "dyl".to_owned(),
                    vec![
                        format!("{api} dyl/api-token"),
                        format!("git-credentials {git} dyl/git-credentials"),
                    ]
                ),
                ("sam".to_owned(), vec![format!("{api} sam/api-token")]),
            ]
        )
    );
    assert_eq!(
        readable(dev),
        (
            vec![format!("{api} api-token"), format!("{relay} relay-key")],
            vec![(
                "dyl".to_owned(),
                vec![
                    format!("{api} dyl/api-token"),
                    format!("git-credentials {git} dyl/git-credentials"),
                    format!("{relay} dyl/relay-key"),
                ]
            )]
        )
    );
    assert_eq!(
        readable(server),
        (
            vec![],
            vec![(
                "dyl".to_owned(),
                vec![format!("git-credentials {git} dyl/git-credentials")]
            )]
        )
    );
    assert_eq!(readable(plain), (vec![], vec![]));
    let sources: Vec<_> = declaration
        .secrets()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        sources,
        [
            "modules/dev-3/relay/secrets/relay-key.secret",
            "modules/shell/zsh/secrets/api-token.secret",
            git
        ]
    );
    let source = |host: &declaration::Host, file: &str| {
        host.files()
            .iter()
            .find(|managed| managed.to_string() == file)
            .map(|file| file.source.clone())
            .expect("a managed file")
    };
    assert_eq!(
        source(dev, "~dyl/.config/git/config"),
        "users/dyl/home/.config/git/config"
    );
    assert_eq!(source(dev, "~dyl/.zshrc"), "modules/shell/zsh/home/.zshrc");
    assert_eq!(
        source(server, "~dyl/.ssh/config"),
        "modules/default/ssh/home/.ssh/config"
    );
}

// A darwin host is a host of the topology and holds no credential. It holds what its imports
// compose: the modules it lists, and its users, each file owned by the
// user that carries it.
#[test]
fn darwin_host_is_a_host_of_the_topology_without_a_credential() {
    let declaration = open(&fixture()).expect("the fixture");
    let laptop = declaration.host(&name("laptop")).expect("the host");
    assert_eq!(laptop.class(), Class::Darwin);
    assert_eq!(laptop.platform().to_string(), "aarch64-darwin");
    let id = known_root()
        .child(declaration.name())
        .child(laptop.name())
        .id();
    assert_eq!(declaration.topology().hosts().get(laptop.name()), Some(&id));
    let dev = declaration.host(&name("dev-3")).expect("the host");
    assert_eq!(dev.class(), Class::Nixos);
    assert_eq!(
        laptop.modules(),
        [
            "modules/default/ssh",
            "modules/default/time.nix",
            "modules/darwin/dock.nix",
            "modules/laptop/computer",
            "modules/apps/alt",
            "modules/shell/tmux.nix",
            "modules/shell/zsh",
            "users/sam",
            "users/dyl"
        ]
    );
    assert_eq!(
        dev.modules(),
        [
            "modules/default/ssh",
            "modules/default/time.nix",
            "modules/nixos/firewall.nix",
            "modules/nixos/openssh.nix",
            "modules/nixos/tuning.nix",
            "modules/dev-3/console.nix",
            "modules/dev-3/desktop.nix",
            "modules/dev-3/relay",
            "modules/shell/tmux.nix",
            "modules/shell/zsh",
            "users/dyl"
        ]
    );
    let users: Vec<_> = laptop.users().iter().map(UserName::as_str).collect();
    assert_eq!(users, ["sam", "dyl"]);
    let files: Vec<_> = laptop
        .files()
        .iter()
        .map(|file| (file.to_string(), file.source.as_str()))
        .collect();
    assert_eq!(
        files,
        [
            (
                "~sam/.ssh/config".to_owned(),
                "modules/default/ssh/home/.ssh/config"
            ),
            (
                "~dyl/.ssh/config".to_owned(),
                "modules/default/ssh/home/.ssh/config"
            ),
            (
                "~sam/.hushlogin".to_owned(),
                "modules/laptop/computer/home/.hushlogin"
            ),
            (
                "~dyl/.hushlogin".to_owned(),
                "modules/laptop/computer/home/.hushlogin"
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
        ]
    );
    let refused = declaration
        .credential(&known_root(), laptop)
        .expect_err("no credential");
    assert!(declared(&refused), "{refused:?}");
}

// Two sources of one destination on a darwin host are refused, as on a NixOS host.
#[test]
fn darwin_host_refuses_two_sources_for_one_destination() {
    let dir = fixture_copy();
    fs::create_dir_all(dir.path().join("users/sam/home")).expect("the home tree");
    fs::write(dir.path().join("users/sam/home/.hushlogin"), "").expect("a second source");
    let refused = open(dir.path()).expect_err("two sources");
    assert!(matches!(refused, Error::Declared { .. }), "{refused:?}");
    expect!["duplicate source for `~sam/.hushlogin` on host `laptop`: `modules/laptop/computer/home/.hushlogin` and `users/sam/home/.hushlogin`"].assert_eq(&render(&refused));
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
        declaration::directory(dir.path()).expect("the directory"),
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

    let locket = known_root().child(&name("dev"));
    let id = |host: &str| locket.child(&name(host)).id();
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
    assert_eq!(*roles.log(), name("dev-3"));
    assert_eq!(
        roles.store().collect::<Vec<_>>(),
        [&name("dev-3"), &name("local-server")]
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

// A host's credential carries its locket's id and the log's, the log's seed is sealed to the log's
// host, and only the root the lock
// was authored under mints one.
#[test]
fn credential_is_minted_under_the_lock_root() {
    let declaration = open(&fixture()).expect("the fixture");
    let root = known_root();
    let host = declaration.host(&name("dev-3")).expect("the host");
    let credential = declaration.credential(&root, host).expect("a credential");
    assert_eq!(credential.locket(), declaration.id());
    let locket = root.child(&name("dev"));
    assert_eq!(credential.seed().id(), locket.child(&name("dev-3")).id());
    assert_eq!(credential.log(), locket.log().id());
    let log = host.name();
    assert_eq!(
        locket
            .child(log)
            .open_log(declaration.log())
            .expect("the log host's")
            .id(),
        locket.log().id()
    );
    let refusal = declaration
        .credential(&Seed::<Root>::generate(), host)
        .expect_err("another root");
    assert!(matches!(refusal, Error::Root { .. }), "{refusal}");
    let refusal = declaration
        .host(&name("ghost"))
        .expect_err("an undeclared host");
    assert!(matches!(refusal, Error::UnknownHost { .. }), "{refusal}");
}

// The locket's relay is the one its file declares: every credential and the membership carry it,
// and a membership read from the locket's file alone is the declaration's.
#[test]
fn relay_is_the_one_the_declaration_names() {
    let declaration = open(&fixture()).expect("the fixture");
    let host = declaration.host(&name("dev-3")).expect("the host");
    let credential = declaration
        .credential(&known_root(), host)
        .expect("a credential");
    assert_eq!(
        (
            declaration.membership().locket().relay(),
            credential.relay()
        ),
        (None, None)
    );

    let dir = fixture_copy();
    rewrite(dir.path(), MANIFEST, |text| {
        let darwin = "nix-darwin = \"github:nix-darwin/nix-darwin\"";
        assert!(text.contains(darwin));
        text.replacen(
            darwin,
            &format!("{darwin}\nrelay      = \"https://relay.example.org\""),
            1,
        )
    });
    let declaration = open(dir.path()).expect("a declaration with a relay");
    let host = declaration.host(&name("dev-3")).expect("the host");
    let credential = declaration
        .credential(&known_root(), host)
        .expect("a credential");
    let relay = credential.relay().map(|relay| relay.as_str());
    assert_eq!(relay, Some("https://relay.example.org/"));
    assert_eq!(
        declaration.membership().locket().relay(),
        credential.relay()
    );
    let membership =
        Membership::open(dir.path().join(MANIFEST), &known_root()).expect("the membership");
    assert_eq!(membership, declaration.membership());
}

/// Writes the accounts `accounts/` declares in `dir`: the Cloudflare zones `012.dev` and
/// `cover.dev`, and the GitHub owner `012-dev`.
fn with_services(dir: &Path) {
    for account in [
        "cloudflare/012.dev",
        "cloudflare/cover.dev",
        "github/012-dev",
    ] {
        let path = dir.join("accounts").join(format!("{account}.toml"));
        fs::create_dir_all(path.parent().expect("a provider")).expect("the provider's directory");
        fs::write(path, "").expect("the account");
    }
}

/// Reads the accounts of the declaration `dir` under the known-answer root, and returns what
/// its plan could not read, with why: each provider whose token failed, here before any call.
async fn unread(dir: &Path) -> Vec<(String, String)> {
    let accounts =
        declaration::accounts(dir, &known_root(), Hosts::Absent, None).expect("the accounts");
    accounts
        .plan()
        .await
        .unread()
        .iter()
        .map(|(subject, why)| (subject.to_string(), why.message().to_owned()))
        .collect()
}

/// Returns the refusal of the accounts of a declaration `edit` writes.
fn services_refused(case: &str, edit: impl FnOnce(&Path)) -> Error {
    let dir = tempfile::tempdir().expect("a directory");
    with_services(dir.path());
    edit(dir.path());
    declaration::accounts(dir.path(), &known_root(), Hosts::Absent, None).expect_err(case)
}

// The accounts are read from `accounts/` at the declaration's root, which holds no
// locket: a provider whose token is missing is unread once, whatever its count of accounts, naming
// the token to seal; a declaration without `accounts/` declares nothing. A file under a provider
// other than its token or TOML, an account's directory, naming its file, and a directory naming
// no provider are refused.
#[tokio::test(flavor = "multi_thread")]
async fn services_are_read_from_the_declarations_root_without_a_cluster() {
    let dir = tempfile::tempdir().expect("a directory");
    assert!(unread(dir.path()).await.is_empty());
    with_services(dir.path());
    let missing = |provider: &str| {
        let token = format!("accounts/{provider}/token.secret");
        (
            provider.to_owned(),
            format!("secret `{token}` not found; seal it with `locket seal {token}`"),
        )
    };
    assert_eq!(
        unread(dir.path()).await,
        [missing("cloudflare"), missing("github")]
    );

    for (case, file) in [
        ("a file under a provider", "cloudflare/notes.txt"),
        ("a token of an account", "cloudflare/012.dev.secret"),
        ("a file with no account's name", "cloudflare/.toml"),
    ] {
        let refusal = services_refused(case, |dir| {
            fs::write(dir.join("accounts").join(file), b"").expect("the file");
        });
        assert!(declared(&refusal), "{case}: {refusal:?}");
    }
    let refusal = services_refused("an account's directory", |dir| {
        let path = dir.join("accounts/github/acme");
        fs::create_dir_all(&path).expect("the directory");
        fs::write(path.join("default.toml"), b"").expect("the file");
    });
    assert!(declared(&refusal), "{refusal:?}");
    let refusal = services_refused("a token of no provider's", |dir| {
        let path = dir.join("accounts/aws");
        fs::create_dir_all(&path).expect("the directory");
        fs::write(path.join("token.secret"), b"").expect("the file");
    });
    assert!(declared(&refusal), "{refusal:?}");
}

// `cost` reads each Google Cloud project a host of the locket runs in and each whose file names
// its billing export: one that names its export with the provider's token, which a missing
// token fails, and one that names none not at all. A host in an undeclared project, or no
// project to read, is refused with what to write.
#[tokio::test(flavor = "multi_thread")]
async fn cost_reads_the_lockets_projects_and_those_naming_an_export() {
    let dir = fixture_copy();
    let infrastructure = dir.path();
    let file = infrastructure.join(MANIFEST);
    let refusal = |file| async move {
        let refused = declaration::cost(infrastructure, &known_root(), file).await;
        render(&refused.expect_err("a refusal"))
    };
    let mut refusals = vec![refusal(Some(file.as_path())).await];
    rewrite(infrastructure, MANIFEST, |text| {
        text + "\n[hosts.web]\nsystem = { project = \"plain\", zone = \"us-central1-a\", \
                machine-type = \"c4a-standard-4\", disk = \"100GiB\" }\n\
                modules = [\"default\", \"nixos\"]\n"
    });
    refusals.push(refusal(Some(file.as_path())).await);
    expect![[r#"
        no Google Cloud project to read
          help: run a host in one, or name a project's billing export as `billing-export = "<project>.<dataset>"` in `accounts/google-cloud/<project>.toml`
        unknown project `plain` of host `web`
          help: declare it as `accounts/google-cloud/plain.toml`"#]]
    .assert_eq(&refusals.join("\n"));
    let projects = infrastructure.join("accounts/google-cloud");
    fs::create_dir_all(&projects).expect("the provider's directory");
    fs::write(projects.join("plain.toml"), "number = 2\n").expect("a project");
    fs::write(projects.join("unused.toml"), "number = 3\n").expect("a project");
    fs::write(
        projects.join("billed.toml"),
        "number = 1\nbilling-export = \"billed.billing\"\n",
    )
    .expect("a project");
    let costs = declaration::cost(infrastructure, &known_root(), Some(&file))
        .await
        .expect("the projects");
    let read: Vec<(&str, Option<&str>)> = (costs.iter())
        .map(|(project, cost)| {
            let why = cost
                .as_ref()
                .map(|cost| cost.as_ref().err().map(|why| why.message()));
            (project.as_str(), why.flatten())
        })
        .collect();
    assert_eq!(
        read,
        [
            (
                "billed",
                Some(
                    "secret `accounts/google-cloud/token.secret` not found; seal it with \
                     `locket seal accounts/google-cloud/token.secret`"
                )
            ),
            ("plain", None),
        ]
    );
}

// The refusals of `accounts/` read as the snapshot shows.
#[test]
fn account_refusals_render() {
    let mut rendered = String::new();
    for (case, edit) in [
        (
            "a file under a provider",
            Box::new(|dir: &Path| {
                fs::write(dir.join("accounts/cloudflare/notes.txt"), b"").expect("the file")
            }) as Box<dyn FnOnce(&Path)>,
        ),
        (
            "an account's directory",
            Box::new(|dir: &Path| {
                let path = dir.join("accounts/github/acme");
                fs::create_dir_all(&path).expect("the directory");
                fs::write(path.join("default.toml"), b"").expect("the file");
            }),
        ),
        (
            "a token of no provider's",
            Box::new(|dir: &Path| {
                let path = dir.join("accounts/aws");
                fs::create_dir_all(&path).expect("the directory");
                fs::write(path.join("token.secret"), b"").expect("the file");
            }),
        ),
    ] {
        let refusal = services_refused(case, edit);
        rendered.push_str(&format!("{case}: {}\n", render(&refusal)));
    }
    expect![[r#"
        a file under a provider: unexpected `accounts/cloudflare/notes.txt`: expected `accounts/<provider>/token.secret` and `accounts/<provider>/<account>.toml`
        an account's directory: unexpected directory `accounts/github/acme`: an account is one file, `accounts/github/acme.toml`
        a token of no provider's: unknown provider `aws` in `accounts/`
    "#]].assert_eq(&rendered);
}

// A host's state version is the locket's of its class: a release for NixOS, a number for
// nix-darwin, and none for a class the locket states none of. A host's own `state-version` and
// one of a class the locket has no host of are refused.
#[test]
fn state_version_is_the_lockets_of_the_hosts_class() {
    let dir = fixture_copy();
    let declaration = open(dir.path()).expect("the fixture");
    let version = |host: &str| {
        declaration
            .host(&name(host))
            .expect("the host")
            .state_version()
            .cloned()
    };
    assert_eq!(
        version("dev-5"),
        Some(StateVersion::Release("26.11".into()))
    );
    assert_eq!(version("laptop"), Some(StateVersion::Number(6)));

    let stated = "state-version = { nixos = \"26.11\", darwin = 6 }";
    rewrite(dir.path(), MANIFEST, |text| {
        assert!(text.contains(stated));
        text.replacen(stated, "state-version = { darwin = 6 }", 1)
    });
    let declaration = open(dir.path()).expect("a locket without a NixOS state version");
    let dev_5 = declaration.host(&name("dev-5")).expect("the host");
    assert_eq!(dev_5.state_version(), None);
    assert_eq!(dev_5.class(), Class::Nixos);

    rewrite(dir.path(), MANIFEST, |text| {
        text.replacen(
            "[hosts.dev-5]\n",
            "[hosts.dev-5]\nstate-version = \"26.11\"\n",
            1,
        )
    });
    let refusal = open(dir.path()).expect_err("a host's own state version");
    assert!(matches!(refusal, Error::Toml { .. }), "{refusal:?}");

    rewrite(dir.path(), MANIFEST, |text| {
        text.replacen("state-version = \"26.11\"\n", "", 1)
            .replacen(
                "state-version = { darwin = 6 }",
                "state-version = { darwin = 6, nixos = \"26.11\" }",
                1,
            )
    });
    open(dir.path()).expect("the locket's state versions");
}

// The modules `[locket] modules` lists resolve to their parts, as a host's do; a locket that
// lists none holds none.
#[test]
fn the_lockets_modules_resolve_to_their_parts() {
    let dir = fixture_copy();
    assert!(open(dir.path()).expect("the fixture").modules().is_empty());
    rewrite(dir.path(), MANIFEST, |text| {
        text.replacen(
            "state-version = { nixos",
            "modules = [\"shell\"]\nstate-version = { nixos",
            1,
        )
    });
    let declaration = open(dir.path()).expect("the locket's modules");
    assert_eq!(
        declaration.modules(),
        ["modules/shell/tmux.nix", "modules/shell/zsh"]
    );
}

/// Returns what the plan of the accounts of `dir` could not read, as `<subject>: <why>`, its
/// Google Cloud projects' resources declared by `hosts`.
async fn unread_beside(dir: &Path, hosts: Hosts<'_>) -> Vec<String> {
    let accounts = declaration::accounts(dir, &known_root(), hosts, None).expect("the accounts");
    let plan = accounts.plan().await;
    plan.unread()
        .iter()
        .map(|(subject, why)| format!("{subject}: {}", why.message()))
        .collect()
}

// A cloud host resolves with its instance in the project it names, and once evaluated declares
// its project's resources beside the accounts of `accounts/`, its firewall rule admitting the
// ports its system's firewall admits: a project its hosts name is read, here unread for its
// missing token; without the locket, or with one not evaluated, it is not read; a cloud host
// without requirements, and one naming a project `accounts/` does not declare, are refused.
#[tokio::test(flavor = "multi_thread")]
async fn cloud_hosts_declare_their_projects_resources() {
    let dir = fixture_copy();
    rewrite(dir.path(), MANIFEST, |text| {
        text + "\n[hosts.forge]\nsystem = { project = \"acme-infra\", zone = \"us-central1-a\", \
                machine-type = \"c4a-standard-4\", disk = \"100GiB\" }\n"
    });
    let projects = dir.path().join("accounts/google-cloud");
    fs::create_dir_all(&projects).expect("the provider");
    fs::write(projects.join("acme-infra.toml"), "number = 123456789012\n").expect("the project");
    let declaration = open(dir.path()).expect("the declaration");
    let forge = declaration.host(&name("forge")).expect("the cloud host");
    assert!(matches!(forge.machine(), Machine::Cloud(_)));
    assert_eq!(forge.platform().to_string(), "aarch64-linux");
    let dev_5 = declaration.host(&name("dev-5")).expect("a host");
    assert!(matches!(dev_5.machine(), Machine::Own(_)));
    let requirements = BTreeMap::from([(
        name("forge"),
        Requirements {
            ports: BTreeSet::from(["443/tcp".parse().expect("a port")]),
            ..Requirements::default()
        },
    )]);
    let (records, previous) = (Records::new(), BTreeMap::new());
    let evaluated = Hosts::Evaluated {
        locket: &declaration,
        records: &records,
        requirements: &requirements,
        previous: &previous,
    };
    let accounts =
        declaration::accounts(dir.path(), &known_root(), evaluated, None).expect("the accounts");
    let firewall = accounts
        .declared()
        .resources()
        .iter()
        .find(|(resource, _)| resource.to_string() == "google-cloud/acme-infra/firewall/forge")
        .map(|(_, fields)| fields["allowed"].clone());
    assert_eq!(firewall, Some(serde_json::json!(["tcp:443"])));

    assert_eq!(
        unread_beside(dir.path(), evaluated).await,
        [
            "google-cloud: secret `accounts/google-cloud/token.secret` not found; seal it with \
             `locket seal accounts/google-cloud/token.secret`"
        ]
    );
    for locket in [Hosts::Absent, Hosts::Unevaluated] {
        assert_eq!(
            unread_beside(dir.path(), locket).await,
            ["google-cloud: not read: its resources derive from the locket's hosts"]
        );
    }

    let refused = declaration::accounts(
        dir.path(),
        &known_root(),
        Hosts::Evaluated {
            locket: &declaration,
            records: &records,
            requirements: &BTreeMap::new(),
            previous: &previous,
        },
        None,
    )
    .expect_err("a cloud host without requirements");
    assert!(declared(&refused), "{refused:?}");

    rewrite(dir.path(), MANIFEST, |text| {
        text.replace("project = \"acme-infra\"", "project = \"other-project\"")
    });
    let refused = open(dir.path()).expect_err("an undeclared project");
    expect![[r#"
        unknown project `other-project` of host `forge`
          help: declare it as `accounts/google-cloud/other-project.toml`"#]]
    .assert_eq(&render(&refused));
}

// A store host on Google Cloud declares the bucket and its service account only when `[locket]
// bucket` names its project; without the key its project holds neither, and its instance runs
// as no service account.
#[test]
fn the_bucket_is_declared_by_the_lockets_file() {
    let dir = fixture_copy();
    rewrite(dir.path(), MANIFEST, |text| {
        text.replace(
            r#"store   = ["dev-3", "local-server"]"#,
            r#"store   = ["dev-3", "local-server", "forge"]"#,
        ) + "\n[hosts.forge]\nsystem = { project = \"acme-infra\", zone = \"us-central1-a\", \
               machine-type = \"c4a-standard-4\", disk = \"100GiB\" }\n"
    });
    let projects = dir.path().join("accounts/google-cloud");
    fs::create_dir_all(&projects).expect("the provider");
    fs::write(projects.join("acme-infra.toml"), "number = 123456789012\n").expect("the project");
    let requirements = BTreeMap::from([(name("forge"), Requirements::default())]);
    let (records, previous) = (Records::new(), BTreeMap::new());
    let declared = |dir: &Path| {
        let declaration = open(dir).expect("the declaration");
        let evaluated = Hosts::Evaluated {
            locket: &declaration,
            records: &records,
            requirements: &requirements,
            previous: &previous,
        };
        let accounts =
            declaration::accounts(dir, &known_root(), evaluated, None).expect("the accounts");
        let resources = accounts.declared().resources().clone();
        let bucket = ["bucket", "service_account"].map(|kind| {
            resources
                .keys()
                .any(|resource| resource.to_string() == format!("google-cloud/acme-infra/{kind}"))
        });
        let (_, instance) = resources
            .iter()
            .find(|(resource, _)| resource.to_string() == "google-cloud/acme-infra/instance/forge")
            .expect("the instance");
        let account = instance
            .get("serviceAccount")
            .and_then(serde_json::Value::as_str);
        (bucket, account.map(str::to_owned))
    };
    assert_eq!(declared(dir.path()), ([false, false], None));
    rewrite(dir.path(), MANIFEST, |text| {
        text.replacen(
            "[locket]\n",
            "[locket]\nbucket = { project = \"acme-infra\" }\n",
            1,
        )
    });
    let (bucket, account) = declared(dir.path());
    assert_eq!(bucket, [true, true]);
    assert_eq!(
        account.as_deref(),
        Some("dev-store@acme-infra.iam.gserviceaccount.com")
    );
}

// A host runs the apps its `apps` names, each `apps/<app>.nix`; an app no host names is still
// read. An app a host names without its file is refused naming the file to write, and an app
// whose domain no zone of `accounts/cloudflare/` holds is refused.
#[test]
fn a_host_runs_the_apps_it_names() {
    let dir = fixture_copy();
    let apps = dir.path().join("apps");
    fs::create_dir_all(&apps).expect("apps/");
    fs::write(
        apps.join("site.nix"),
        "{\n  source = \"github:o/site\";\n  domain = \"www.example.org\";\n}\n",
    )
    .expect("an app");
    fs::write(apps.join("spare.nix"), "{ source = \"github:o/spare\"; }\n").expect("an app");
    let zones = dir.path().join("accounts/cloudflare");
    fs::create_dir_all(&zones).expect("the provider");
    fs::write(zones.join("example.org.toml"), "").expect("the zone");
    rewrite(dir.path(), MANIFEST, |text| {
        text.replacen(
            "[hosts.dev-5]\n",
            "[hosts.dev-5]\napps           = [\"site\"]\n",
            1,
        )
    });
    with_gateway(dir.path());
    let declaration = open(dir.path()).expect("the declaration");
    let dev_5 = declaration.host(&name("dev-5")).expect("a host");
    assert_eq!(
        dev_5.apps().iter().map(AppName::as_str).collect::<Vec<_>>(),
        ["site"]
    );
    let site = &declaration.apps()[&"site".to_owned().try_into().expect("a name")];
    assert_eq!(site.source().to_string(), "github:o/site");
    assert_eq!(declaration.apps().len(), 2);

    fs::remove_file(zones.join("example.org.toml")).expect("the zone removed");
    let refused = open(dir.path()).expect_err("a domain of no zone");
    expect![[r#"
        unknown zone of domain `www.example.org` of app `site`
          help: declare the zone that holds it as `accounts/cloudflare/<zone>.toml`"#]]
    .assert_eq(&render(&refused));

    fs::remove_file(apps.join("site.nix")).expect("the app removed");
    let refused = open(dir.path()).expect_err("an app without its file");
    expect![[r#"
        unknown app `site` of host `dev-5`
          help: write `apps/site.nix`"#]]
    .assert_eq(&render(&refused));
}

/// Adds the cloud host `edge`, in project `acme-infra`, holding `gateway`.
fn with_gateway(dir: &Path) {
    rewrite(dir, MANIFEST, |text| {
        text.replacen("[roles]\n", "[roles]\ngateway = [\"edge\"]\n", 1)
            + "\n[hosts.edge]\nsystem = { project = \"acme-infra\", zone = \"us-central1-a\", \
             machine-type = \"c4a-standard-1\", disk = \"20GiB\" }\n"
    });
    let projects = dir.join("accounts/google-cloud");
    fs::create_dir_all(&projects).expect("the provider");
    fs::write(projects.join("acme-infra.toml"), "number = 123456789012\n").expect("the project");
}

// A host that runs an app stating a `domain` needs `gateway`: without it the locket is refused,
// naming the role and its definition. `gateway` holds one cloud host: a second host, or a host
// that is not a cloud host, is refused with the definition.
#[test]
fn an_app_with_a_domain_needs_the_gateway() {
    let dir = fixture_copy();
    let apps = dir.path().join("apps");
    fs::create_dir_all(&apps).expect("apps/");
    let site = "{ source = \"github:o/site\"; domain = \"example.org\"; }\n";
    fs::write(apps.join("site.nix"), site).expect("an app");
    let zones = dir.path().join("accounts/cloudflare");
    fs::create_dir_all(&zones).expect("the provider");
    fs::write(zones.join("example.org.toml"), "").expect("the zone");
    rewrite(dir.path(), MANIFEST, |text| {
        text.replacen("[hosts.dev-5]\n", "[hosts.dev-5]\napps = [\"site\"]\n", 1)
    });
    let refused = open(dir.path()).expect_err("a domain and no gateway");
    expect![[r#"
        missing role `gateway` for domain `example.org` of app `site` on host `dev-5`
          help: `gateway` terminates HTTPS for each app's `domain` with a certificate it obtains by ACME (TLS-ALPN-01) and forwards each request over iroh to a host that runs the app, and forwards each TCP connection to a listener's port to the listener's host, behind a PROXY protocol header; a host of it is a Google Cloud host, the one kind whose public address locket knows, with TCP ports 80, 443 and each listener's opened by no other module; the locket needs one host at most, since a name has one address and TLS-ALPN-01 validates at whichever address it reaches; `accounts/cloudflare/<zone>.toml` for the zone of each app's `domain` and each listener's name; and no other host answering to a name or, on Google Cloud, opening a port but its endpoint's UDP port; it enables TCP 80, 443 and each listener's port in the host's firewall and its cloud firewall rule, and an address record of each app's `domain` and each listener's name at the host; needed when a host runs an app that states a `domain`, or states `locket.listeners`"#]].assert_eq(&render(&refused));

    with_gateway(dir.path());
    let declaration = open(dir.path()).expect("the declaration");
    let gateway = declaration.gateway().expect("the gateway");
    assert_eq!(gateway.name(), &name("edge"));
    assert!(
        declaration
            .topology()
            .roles()
            .held(&name("edge"))
            .next()
            .is_none()
    );

    let mut rendered = String::new();
    for (case, roles) in [
        ("a second host", "gateway = [\"edge\", \"dev-5\"]"),
        ("no cloud host", "gateway = [\"dev-5\"]"),
    ] {
        let edited = tempfile::tempdir().expect("a directory");
        copy(dir.path(), edited.path(), |_| true);
        rewrite(edited.path(), MANIFEST, |text| {
            text.replacen("gateway = [\"edge\"]", roles, 1)
        });
        let refused = open(edited.path()).expect_err(case);
        assert!(declared(&refused), "{case}: {refused:?}");
        rendered.push_str(&format!("{case}: {}\n", chain(&refused)));
    }
    expect![[r#"
        a second host: second host `dev-5` in role `gateway`
        no cloud host: role `gateway` not permitted on host `dev-5`
    "#]]
    .assert_eq(&rendered);

    // A host named twice in a role is a grammar error of the file.
    rewrite(dir.path(), MANIFEST, |text| {
        text.replacen("gateway = [\"edge\"]", "gateway = [\"edge\", \"edge\"]", 1)
    });
    let refused = open(dir.path()).expect_err("a host twice");
    assert!(matches!(refused, Error::Toml { .. }), "{refused:?}");
}

// Every entry beside the locket's file that no locket of its chain names is listed: a module no
// host and no `[locket] modules` lists, a user and an app no host lists, a Google Cloud project
// no cloud host names, and the provider's token until a cloud host names a project.
#[test]
fn entries_nothing_names_are_listed() {
    let dir = fixture_copy();
    let declaration = open(dir.path()).expect("the declaration");
    assert_eq!(
        declaration.unnamed().expect("the chain's files"),
        Vec::<PathBuf>::new()
    );
    for folder in ["modules/spare", "users/spare"] {
        fs::create_dir_all(dir.path().join(folder)).expect("a folder");
        fs::write(dir.path().join(folder).join("default.nix"), "{ }\n").expect("a part");
    }
    fs::create_dir_all(dir.path().join("apps")).expect("apps/");
    fs::write(
        dir.path().join("apps/spare.nix"),
        "{ source = \"github:o/spare\"; }\n",
    )
    .expect("an app");
    let projects = dir.path().join("accounts/google-cloud");
    fs::create_dir_all(&projects).expect("the provider");
    fs::write(projects.join("spare.toml"), "number = 123456789012\n").expect("a project");
    fs::write(projects.join("token.secret"), "").expect("the provider's token");
    let declaration = open(dir.path()).expect("the declaration");
    assert_eq!(
        declaration.unnamed().expect("the chain's files"),
        [
            "modules/spare",
            "users/spare",
            "apps/spare.nix",
            "accounts/google-cloud/spare.toml",
            "accounts/google-cloud/token.secret",
        ]
        .map(PathBuf::from)
    );

    rewrite(dir.path(), MANIFEST, |text| {
        text + "\n[hosts.edge]\nsystem = { project = \"acme-infra\", zone = \"us-central1-a\", \
                machine-type = \"c4a-standard-1\", disk = \"20GiB\" }\n"
    });
    fs::write(projects.join("acme-infra.toml"), "number = 123456789012\n").expect("the project");
    let declaration = open(dir.path()).expect("the declaration");
    assert_eq!(
        declaration.unnamed().expect("the chain's files"),
        [
            "modules/spare",
            "users/spare",
            "apps/spare.nix",
            "accounts/google-cloud/spare.toml",
        ]
        .map(PathBuf::from)
    );

    fs::create_dir_all(dir.path().join("modules/zones")).expect("a module");
    fs::write(
        dir.path().join("modules/zones/apex.nix"),
        "{ locket = { }; }\n",
    )
    .expect("a part");
    let unnamed = open(dir.path())
        .expect("the declaration")
        .unnamed()
        .expect("the chain's files");
    assert!(
        unnamed.contains(&PathBuf::from("modules/zones")),
        "{unnamed:?}"
    );
    rewrite(dir.path(), MANIFEST, |text| {
        text.replacen(
            "state-version = { nixos",
            "modules = [\"zones\"]\nstate-version = { nixos",
            1,
        )
    });
    let unnamed = open(dir.path())
        .expect("the locket's module")
        .unnamed()
        .expect("the chain's files");
    assert!(
        !unnamed.contains(&PathBuf::from("modules/zones")),
        "{unnamed:?}"
    );
}

// In a locket with a gateway, the gateway alone answers to names and opens public ports: a name
// of another host, and a port of another cloud host but its endpoint's UDP port, are refused,
// naming the host and the role's definition; a host off the cloud opens what it opens.
#[test]
fn the_gateway_is_the_public_edge() {
    let dir = fixture_copy();
    with_gateway(dir.path());
    rewrite(dir.path(), MANIFEST, |text| {
        text + "\n[hosts.forge]\nsystem = { project = \"acme-infra\", zone = \"us-central1-a\", \
                machine-type = \"c4a-standard-4\", disk = \"100GiB\" }\n"
    });
    let declaration = open(dir.path()).expect("the declaration");
    let required = |host: &str, ports: &[&str], names: &[&str]| {
        let requirements = Requirements {
            ports: ports
                .iter()
                .map(|port| port.parse().expect("a port"))
                .collect(),
            names: names
                .iter()
                .map(|name| name.parse().expect("a name"))
                .collect(),
            ..Requirements::default()
        };
        (name(host), requirements)
    };
    let accounts = |requirements: &[(Name, Requirements)]| {
        let requirements = requirements.iter().cloned().collect();
        let (records, previous) = (Records::new(), BTreeMap::new());
        let evaluated = Hosts::Evaluated {
            locket: &declaration,
            records: &records,
            requirements: &requirements,
            previous: &previous,
        };
        declaration::accounts(dir.path(), &known_root(), evaluated, None)
    };
    let edge = required("edge", &["25/tcp", "443/tcp"], &[]);
    accounts(&[
        edge.clone(),
        required("forge", &["23566/udp"], &[]),
        required("dev-5", &["22/tcp"], &[]),
    ])
    .expect("the gateway's ports alone");
    for (other, refusal) in [
        (
            required("forge", &["25/tcp", "23566/udp"], &[]),
            "public port `25/tcp` on host `forge`, not the gateway",
        ),
        (
            required("dev-5", &[], &["mail.example.com"]),
            "name `mail.example.com` on host `dev-5`, not the gateway `edge`",
        ),
    ] {
        let forge = required("forge", &[], &[]);
        let refused = accounts(&[edge.clone(), forge, other]).expect_err("a public edge beside");
        assert_eq!(refused.to_string(), refusal);
        assert!(
            refused
                .help()
                .is_some_and(|help| help.starts_with("`gateway` terminates")),
            "{:?}",
            refused.help()
        );
    }
}
