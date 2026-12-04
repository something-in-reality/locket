//! The crate against a real tree, through its public surface. `tests/fixture/` is a locket whose
//! secrets are what authoring writes under the known-answer root. `BLESS=1` re-authors them.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use declaration::{Class, Error, Locket, Membership, RekeyedSecret, Secret, StateVersion};
use expect_test::expect;
use identity::{Name, Root, Seed};
use nix::Platform;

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

// A refusal and its causes, joined.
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

// What a locket resolves to is a function of its files: one locket read from two places resolves
// every host alike, and differs in its top alone.
#[test]
fn hosts_hold_no_path_of_the_reader() {
    let one = fixture_copy();
    let two = tempfile::tempdir().expect("a directory");
    copy(&fixture(), &two.path().join("elsewhere"), |_| true);
    let one = open(one.path()).expect("the first copy");
    let two = open(&two.path().join("elsewhere")).expect("the second copy");
    assert!(one.hosts().eq(two.hosts()));
    assert_eq!(one.directory(), two.directory());
}

const MANIFEST: &str = "chain/dev.toml";

/// Every secret rekeyed for each of the fixture's hosts, with the host and the plaintext it
/// opens to.
fn rekeyed(locket: &Locket) -> Vec<(Name, RekeyedSecret, Vec<u8>)> {
    let plaintext = |source: &str| {
        SECRETS
            .iter()
            .find(|(secret, _)| *secret == source)
            .map(|(_, plaintext)| plaintext.to_vec())
            .expect("a known secret")
    };
    let mut rekeyed = Vec::new();
    for host in locket.hosts() {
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
    let locket = open(&fixture()).expect("the fixture");
    let seed = known_root().child(&name("dev"));
    let rekeyed = rekeyed(&locket);
    assert_eq!(rekeyed.len(), 10, "{rekeyed:?}");
    for (host, secret, plaintext) in &rekeyed {
        let opened = secret
            .open(&seed.child(host))
            .expect("its own secret opens");
        assert_eq!(*opened, *plaintext, "{host}");
        for other in ["dev-3", "local-server", "laptop", "dev-5"].map(name) {
            if &other != host {
                assert!(
                    secret.open(&seed.child(&other)).is_err(),
                    "{host} for {other}"
                );
            }
        }
        let [source, _] = &secret.associated_data;
        let moved = seed
            .child(host)
            .open(&[source.as_bytes(), b"elsewhere"], &secret.sealed);
        assert!(moved.is_err(), "{source} opened elsewhere");
    }
}

// Each host resolves its platform, its machine under its kind, its parts in import order, its
// users' files and its class's state version; the locket its store hosts and its
// identity.
#[test]
fn hosts_resolve_their_parts_files_and_machines() {
    let locket = open(&fixture()).expect("the fixture");
    assert_eq!(locket.name().as_str(), "dev");
    assert_eq!(locket.store(), ["dev-3", "local-server"].map(name));
    let seed = known_root().child(&name("dev"));
    assert_eq!(locket.id(), seed.id());
    let stores = ["dev-3", "local-server"].map(|host| seed.child(&name(host)).id());
    assert_eq!(locket.membership().locket().stores(), stores);
    let dev_3 = locket.host(&name("dev-3")).expect("dev-3");
    assert_eq!(dev_3.id(), seed.child(&name("dev-3")).id());
    assert_eq!(dev_3.system(), Platform::Aarch64Linux);
    assert_eq!(dev_3.class(), Class::Nixos);
    assert_eq!(dev_3.description(), Some("the edge and the log"));
    assert_eq!(dev_3.machine().map(|m| m.kind.as_str()), Some("hypervisor"));
    assert_eq!(
        dev_3.modules(),
        [
            "modules/default/ssh",
            "modules/default/time.nix",
            "modules/nixos/firewall.nix",
            "modules/nixos/openssh.nix",
            "modules/nixos/tuning.nix",
            "modules/dev-3/console.nix",
            "modules/dev-3/edge.nix",
            "modules/dev-3/relay",
            "modules/shell/tmux.nix",
            "modules/shell/zsh",
            "users/dyl",
        ]
    );
    let files: Vec<String> = dev_3.files().iter().map(ToString::to_string).collect();
    assert_eq!(
        files,
        ["~dyl/.ssh/config", "~dyl/.zshrc", "~dyl/.config/git/config"]
    );
    assert_eq!(
        dev_3.state_version(),
        Some(&StateVersion::Release("26.11".to_owned()))
    );
    let laptop = locket.host(&name("laptop")).expect("laptop");
    assert_eq!((laptop.class(), laptop.machine()), (Class::Darwin, None));
    assert_eq!(laptop.state_version(), Some(&StateVersion::Number(6)));
    let names: Vec<&str> = laptop.users().iter().map(|user| user.as_str()).collect();
    assert_eq!(names, ["sam", "dyl"]);
    let refusal = locket.host(&name("ghost")).expect_err("no such host");
    assert!(matches!(refusal, Error::UnknownHost { .. }), "{refusal}");
}

// The credential a host boots with names the locket, the host and the locket's relay, under the
// key the locket was opened with alone.
#[test]
fn credential_is_minted_under_the_locket_key_alone() {
    let locket = open(&fixture()).expect("the fixture");
    let host = locket.host(&name("local-server")).expect("local-server");
    let credential = locket
        .credential(&known_root(), host)
        .expect("a credential");
    assert_eq!(credential.seed().id(), host.id());
    assert_eq!(credential.locket(), locket.id());
    let refusal = locket
        .credential(&Seed::<Root>::generate(), host)
        .expect_err("another key");
    assert!(matches!(refusal, Error::Root { .. }), "{refusal}");
    let membership = Membership::open(fixture().join(MANIFEST), &known_root()).expect("membership");
    assert_eq!(membership, locket.membership());
}

// Each entry of `modules/` and `users/` nothing names is noted.
#[test]
fn an_entry_nothing_names_is_noted() {
    let dir = fixture_copy();
    assert!(
        open(dir.path())
            .expect("the fixture")
            .unnamed()
            .expect("unnamed")
            .is_empty()
    );
    for path in ["modules/spare/tool.nix", "users/ann/default.nix"] {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("directories");
        fs::write(path, "{ }\n").expect("a part");
    }
    let unnamed = open(dir.path())
        .expect("the fixture")
        .unnamed()
        .expect("unnamed");
    assert_eq!(
        unnamed,
        [PathBuf::from("modules/spare"), PathBuf::from("users/ann")]
    );
}

// `accounts/` is handed over whole, and a sealed file there opens under the key.
#[test]
fn accounts_are_handed_over_with_their_sealed_files() {
    let dir = fixture_copy();
    let token: Secret = "accounts/github/token.secret".parse().expect("a secret");
    token
        .write(&known_root(), dir.path(), b"a token")
        .expect("sealed");
    fs::write(
        dir.path().join("accounts/github/acme.toml"),
        "owner = \"acme\"\n",
    )
    .expect("a file");
    let accounts = open(dir.path()).expect("the fixture").accounts();
    assert_eq!(accounts.path(), dir.path().join("accounts"));
    let opened = accounts
        .open(&known_root(), "github/token.secret")
        .expect("the token");
    assert_eq!(*opened, b"a token");
    let absent = accounts
        .open(&known_root(), "resend/token.secret")
        .expect_err("absent");
    let other = accounts
        .open(&Seed::<Root>::generate(), "github/token.secret")
        .expect_err("key");
    assert!(matches!(&absent, Error::NoSecret { .. }), "{absent:?}");
    assert!(
        matches!(&other, Error::Unopened { key: None, .. }),
        "{other:?}"
    );
    let rendered = [render(&absent), render(&other)].join("\n");
    expect![[r#"
        secret `accounts/resend/token.secret` not found
          help: seal it with `locket seal accounts/resend/token.secret`
        failed to open secret `accounts/github/token.secret` with this key
          help: set `LOCKET_KEY` to the key it was sealed under"#]]
    .assert_eq(&rendered);
}

/// Rewrites one file of a copy.
fn rewrite(dir: &Path, relative: &str, change: impl FnOnce(String) -> String) {
    let path = dir.join(relative);
    let text = fs::read_to_string(&path).expect("the file");
    fs::write(&path, change(text)).expect("the file");
}

// What breaks the tree's relations is refused: a host's import as the host's refusal, the
// locket's own modules and its sealed files as the locket's.
#[test]
fn locket_refuses_each_broken_relation() {
    let host = |refusal: &Error| match refusal {
        Error::Host { host, source }
            if matches!(
                **source,
                Error::UnknownImport { .. } | Error::SealedHome { .. }
            ) =>
        {
            Some(host.as_str().to_owned())
        }
        _ => None,
    };
    for (from, to, refused) in [
        (
            "\"dev-3\", \"shell\"]",
            "\"dev-3\", \"ghost\"]",
            Some("dev-3"),
        ),
        (
            "users   = [\"sam\", \"dyl\"]",
            "users   = [\"sam\", \"ann\"]",
            Some("laptop"),
        ),
        ("modules       = [\"zone\"]", "modules = [\"ghost\"]", None),
    ] {
        let dir = fixture_copy();
        rewrite(dir.path(), MANIFEST, |text| {
            assert!(text.contains(from), "{from}");
            text.replacen(from, to, 1)
        });
        let refusal = open(dir.path()).expect_err(to);
        assert_eq!(host(&refusal).as_deref(), refused, "{refusal:?}");
        if refused.is_none() {
            assert!(
                matches!(refusal, Error::UnknownImport { kind: "module", .. }),
                "{refusal:?}"
            );
        }
    }
    let secrets = |dir: &Path| dir.join("modules/dev-3/relay/secrets");
    let dir = fixture_copy();
    fs::copy(
        secrets(dir.path()).join("relay-key.secret"),
        dir.path().join("users/dyl/home/.netrc.secret"),
    )
    .expect("a sealed file in a home");
    let refusal = open(dir.path()).expect_err("a sealed home file");
    assert_eq!(host(&refusal).as_deref(), Some("dev-3"), "{refusal:?}");
    // Version 1, then a length past the bytes that follow it.
    let dir = fixture_copy();
    fs::write(
        secrets(dir.path()).join("relay-key.secret"),
        b"\x00plaintext",
    )
    .expect("a file");
    let refusal = open(dir.path()).expect_err("no sealed bytes");
    assert!(matches!(refusal, Error::Sealed { .. }), "{refusal:?}");
    let dir = fixture_copy();
    let relay_key = secrets(dir.path()).join("relay-key.secret");
    fs::copy(&relay_key, secrets(dir.path()).join("Relay.secret")).expect("a copy");
    let refusal = open(dir.path()).expect_err("no secret's name");
    assert!(matches!(refusal, Error::NotSecret { .. }), "{refusal:?}");
    let dir = fixture_copy();
    let part = dir.path().join("modules/dev-3/relay-2");
    fs::create_dir_all(part.join("secrets")).expect("the directory");
    fs::write(part.join("default.nix"), "{ }\n").expect("the part");
    fs::copy(
        secrets(dir.path()).join("relay-key.secret"),
        part.join("secrets/relay-key.secret"),
    )
    .expect("a copy");
    let refusal = open(dir.path()).expect_err("one name in two parts");
    assert!(
        matches!(&refusal, Error::SecretTwice { name, .. } if name == "relay-key"),
        "{refusal:?}"
    );
}

// Two sources of one destination on a host are refused, naming both.
#[test]
fn a_host_refuses_two_sources_for_one_destination() {
    let dir = fixture_copy();
    fs::create_dir_all(dir.path().join("users/sam/home")).expect("the home tree");
    fs::write(dir.path().join("users/sam/home/.hushlogin"), "").expect("a second source");
    let refused = open(dir.path()).expect_err("two sources");
    assert!(matches!(refused, Error::SourceTwice { .. }), "{refused:?}");
    expect!["duplicate source for `~sam/.hushlogin` on host `laptop`: `modules/laptop/computer/home/.hushlogin` and `users/sam/home/.hushlogin`"].assert_eq(&render(&refused));
}

// The directory value keeps hidden files, executable bits and links, and leaves out `.git` and
// what an ignore file excludes.
#[test]
fn directory_is_the_tree_less_what_ignore_files_exclude() {
    use std::os::unix::fs::PermissionsExt as _;

    use nix::FileSystemObject;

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
    let mode = fs::Permissions::from_mode(0o755);
    fs::set_permissions(dir.path().join("nested/run.sh"), mode).expect("the mode");
    std::os::unix::fs::symlink("run.sh", dir.path().join("nested/link")).expect("a link");

    let regular = |contents: &str, executable| FileSystemObject::Regular {
        executable,
        contents: contents.as_bytes().to_vec(),
    };
    let nested = FileSystemObject::Directory(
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
    );
    let expected = FileSystemObject::Directory(
        [
            (".gitignore".into(), regular("result\n", false)),
            ("nested".into(), nested),
        ]
        .into(),
    );
    assert_eq!(
        declaration::directory(dir.path()).expect("the directory"),
        expected
    );
}

// A secret that an ignore file excludes is no part of the locket: no host may read it.
#[test]
fn ignored_secret_is_never_rekeyed() {
    let dir = fixture_copy();
    fs::write(dir.path().join(".gitignore"), "git-credentials.secret\n").expect("an ignore file");
    let locket = open(dir.path()).expect("the locket");
    for host in locket.hosts() {
        let users = host.secrets().users.values();
        let names = users
            .flat_map(|secrets| secrets.keys())
            .map(ToString::to_string);
        assert!(
            names.into_iter().all(|name| name != "git-credentials"),
            "{}",
            host.name()
        );
    }
    let rekeyed = |locket: &Locket| {
        locket
            .secrets()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    assert!(
        !rekeyed(&locket)
            .iter()
            .any(|secret| secret.ends_with("git-credentials.secret"))
    );
    let all = open(&fixture()).expect("the fixture");
    assert!(
        rekeyed(&all)
            .iter()
            .any(|secret| secret.ends_with("git-credentials.secret"))
    );
}

// The locket's relay is the one its file names: every credential and the membership carry it,
// and a membership read from the locket's file alone is the locket's.
#[test]
fn relay_is_the_one_the_locket_names() {
    let locket = open(&fixture()).expect("the fixture");
    let host = locket.host(&name("dev-3")).expect("the host");
    let credential = locket
        .credential(&known_root(), host)
        .expect("a credential");
    assert_eq!(
        (locket.membership().locket().relay(), credential.relay()),
        (None, None)
    );

    let dir = fixture_copy();
    rewrite(dir.path(), MANIFEST, |text| {
        let darwin = "nix-darwin    = \"github:nix-darwin/nix-darwin\"";
        assert!(text.contains(darwin));
        text.replacen(
            darwin,
            &format!("{darwin}\nrelay = \"https://relay.example.org\""),
            1,
        )
    });
    let locket = open(dir.path()).expect("a locket with a relay");
    let host = locket.host(&name("dev-3")).expect("the host");
    let credential = locket
        .credential(&known_root(), host)
        .expect("a credential");
    let relay = credential.relay().map(|relay| relay.as_str());
    assert_eq!(relay, Some("https://relay.example.org/"));
    assert_eq!(locket.membership().locket().relay(), credential.relay());
    let membership =
        Membership::open(dir.path().join(MANIFEST), &known_root()).expect("the membership");
    assert_eq!(membership, locket.membership());
}
