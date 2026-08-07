//! The crate against a real tree: `tests/fixture/` is a data repo, and the
//! lock and specs authoring writes from it are committed beside it. Every test
//! here goes through the public surface — `Cluster`, build, parse, `Display`,
//! `Eq`, `spec`/`to_spec`, `topology`, `audience` — which is the whole of what
//! a consumer sees. `BLESS=1` re-authors the committed documents after an
//! intentional change.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use identity::{Name, Seed};
use lock::{Belmont, Cluster, Hash, Lock, Nixpkgs, Pins, Resolutions, Root, RootName};

/// The root of trust the fixture is minted from. Fixed, so the cards the
/// committed lock carries are stable; a seed's one entry is a file, and this
/// is that file.
fn seed() -> Seed<identity::Root> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("seed.key");
    fs::write(&path, "07".repeat(32)).expect("writing the seed");
    Seed::<identity::Root>::load(&path).expect("loading the seed")
}

/// The pins a verb resolves and hands to authoring. Fixed for the same reason
/// as the seed: the committed lock moves when the tree moves, and never
/// otherwise.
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

fn tests() -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests"].iter().collect()
}

/// The committed fixture's cluster.
fn fixture() -> Cluster {
    open(&tests().join("fixture/clusters/dev"))
}

/// The cluster at `dir` — the one path every verb takes.
fn open(dir: &Path) -> Cluster {
    Cluster::open(dir).expect("the cluster")
}

/// The fixture copied into a tempdir, for the tests that move the tree.
fn scratch() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for entry in walkdir::WalkDir::new(tests().join("fixture")) {
        let entry = entry.expect("walking the fixture");
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(tests().join("fixture"))
            .expect("walked under the fixture");
        write(
            dir.path(),
            &rel.to_string_lossy(),
            &fs::read(entry.path()).unwrap(),
        );
    }
    dir
}

fn write(root: &Path, rel: &str, body: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("a directory")).expect("creating fixture dirs");
    fs::write(path, body).expect("writing a fixture file");
}

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

fn selection(text: &str) -> RootName {
    text.parse().expect("a selection name")
}

/// Author the cluster's lock: the cards from the seed, everything else from
/// the declaration and the tree.
fn author(cluster: &Cluster) -> Lock {
    Lock::build(cluster, resolutions(cluster)).expect("build")
}

/// The resolutions authoring mints for the cluster.
fn resolutions(cluster: &Cluster) -> Resolutions {
    Resolutions::derive(
        &seed().child(cluster.name()),
        cluster,
        pins(),
        sealed(cluster),
    )
    .expect("the resolutions")
}

/// The sealed table the cluster's lock carries. A seal carries a random
/// nonce, so an address is minted once through the real rewrap and lifted
/// from the committed lock on every run after — `BLESS=1` mints it again,
/// which is what moves the sealed tables and nothing else. A committed lock
/// that no longer parses is a regression in the grammar, so it fails here
/// under its own name rather than reappearing as a fixture that moved.
fn sealed(cluster: &Cluster) -> BTreeMap<String, BTreeMap<Name, Hash>> {
    match fs::read_to_string(cluster.lock_path()) {
        Ok(text) if std::env::var_os("BLESS").is_none() => {
            Lock::parse(&text)
                .expect("the committed lock parses")
                .resolutions()
                .sealed
        }
        _ => rewrap(cluster),
    }
}

/// Every `.secret` file the tree holds, rewrapped for the hosts the
/// declaration places it on — the reading the authoring verb takes, before a
/// lock exists to state it.
fn rewrap(cluster: &Cluster) -> BTreeMap<String, BTreeMap<Name, Hash>> {
    let seed = seed().child(cluster.name());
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
            let blobs = secrets::rewrap(&seed, &audience, &intake);
            let sealed = blobs.iter().map(|(h, b)| (h.clone(), b.hash())).collect();
            (src, sealed)
        })
        .collect()
}

/// The lock and the specs, as authoring writes them — the documents committed
/// beside the fixture — and verification against them, which is the same call
/// with the seed left out. `BLESS=1` writes them; every run holds them.
#[test]
fn the_committed_documents_are_what_authoring_writes() {
    let cluster = fixture();
    let lock = author(&cluster);

    let mut documents = vec![(cluster.lock_path(), lock.to_string())];
    for host in lock.hosts().keys() {
        documents.push((
            tests().join("spec").join(format!("{host}.json")),
            lock.to_spec(host).expect("the host's spec") + "\n",
        ));
    }
    for (path, authored) in documents {
        if std::env::var_os("BLESS").is_some() {
            fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
            fs::write(&path, &authored).expect("blessing");
        }
        let committed =
            fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
        assert_eq!(
            committed,
            authored,
            "{} is not what authoring writes — BLESS=1 re-authors it after an intentional change",
            path.display()
        );
    }

    // Verification lifts the resolutions from the committed lock and builds
    // again — no seed enters, and `Eq` is the whole of the check.
    let committed = Lock::parse(&fs::read_to_string(cluster.lock_path()).expect("the lock"))
        .expect("the committed lock parses");
    assert_eq!(committed, lock);
    assert_eq!(
        Lock::build(&cluster, committed.resolutions()).expect("build"),
        committed
    );
    assert_eq!(Lock::verify(&cluster).expect("verify"), committed);
}

/// The rendering is the grammar, and it parses back to the lock that wrote it.
#[test]
fn the_lock_survives_its_own_rendering() {
    let lock = author(&fixture());
    let rendered = lock.to_string();
    assert_eq!(Lock::parse(&rendered).expect("the rendering parses"), lock);
    for line in [
        "version = 1",
        "belmont = { version = \"0.6.0\", rev = \"0000000000000000000000000000000000000000\" }",
        "[identity]",
        "[features.shell]",
        "[services.object]",
        "[hosts.dev-3]",
        "[[secrets]]",
    ] {
        assert!(rendered.contains(line), "the rendering holds no `{line}`");
    }
}

/// The walk reaches the lock: a group imports its fragments and walks its
/// subtrees, a leaf is the directory nix imports, an empty fragment and a leaf
/// under features/ are packages, and placements carry the destination their
/// tree position states.
#[test]
fn the_lock_states_the_walk() {
    let lock = author(&fixture());
    let shell = &lock.selections(Root::Features)[&selection("shell")];
    assert_eq!(
        shell.modules,
        ["features/shell/tmux.nix", "features/shell/zsh"]
    );
    assert_eq!(shell.packages, ["eza", "zsh"]);
    assert_eq!(shell.files.len(), 1);
    assert_eq!(shell.files[0].path, "~/.zshrc");
    assert!(!shell.files[0].secret);

    // The convention is features/' own, and a placement's suffix comes off
    // its destination and stays in its source.
    let tuning = &lock.selections(Root::Settings)[&selection("tuning")];
    assert!(tuning.packages.is_empty());
    assert_eq!(tuning.modules, ["settings/tuning"]);
    let sealed = tuning
        .files
        .iter()
        .find(|f| f.secret)
        .expect("the sealed file");
    assert_eq!(
        sealed.src,
        "settings/tuning/root/var/lib/secrets/token.secret"
    );
    assert_eq!(sealed.path, "/var/lib/secrets/token");
}

/// A selection's hash is its content: a byte moved anywhere under it moves the
/// hash, and the lock that no longer matches its tree fails to verify.
#[test]
fn a_selections_hash_is_its_content() {
    let repo = scratch();
    let cluster = open(&repo.path().join("clusters/dev"));
    let before = author(&cluster);
    write(
        repo.path(),
        "features/shell/zsh/home/.zshrc",
        b"export EDITOR=vi\n",
    );
    let after = author(&cluster);

    let hash = |lock: &Lock, root, name: &str| lock.selections(root)[&selection(name)].hash;
    assert_ne!(
        hash(&before, Root::Features, "shell"),
        hash(&after, Root::Features, "shell")
    );
    assert_eq!(
        hash(&before, Root::Settings, "tuning"),
        hash(&after, Root::Settings, "tuning"),
        "a selection's hash covers that selection"
    );
    let err = format!("{:#}", Lock::verify(&cluster).unwrap_err());
    assert!(err.contains("re-author the lock"), "{err}");
}

/// The cards are the seed's own, and the topology is derived from them: what
/// the cluster dials is computed from what the lock records.
#[test]
fn the_cards_are_the_seeds_and_the_topology_is_the_cards() {
    let lock = author(&fixture());
    let cluster = seed().child(&name("dev"));
    assert_eq!(lock.identity().cluster, cluster.endpoint_id());
    for host in ["dev-3", "local-server"] {
        assert_eq!(
            lock.hosts()[&name(host)].identity,
            cluster.child(&name(host)).endpoint_id()
        );
    }
    let topology = lock.topology();
    assert_eq!(topology.log, [lock.hosts()[&name("dev-3")].identity]);
    assert_eq!(
        topology.object,
        [lock.hosts()[&name("local-server")].identity]
    );
}

/// A host declared after the lock was authored has no card to build with, and
/// the refusal names the seed the cards are minted from.
#[test]
fn a_host_without_a_card_names_the_seed_that_mints_one() {
    let repo = scratch();
    let cluster = open(&repo.path().join("clusters/dev"));
    let resolutions = author(&cluster).resolutions();
    let declaration = fs::read_to_string(cluster.dir().join("cluster.toml")).unwrap();
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        format!(
            "{declaration}\n[nixos.hosts.dev-4]\nlocation = \"metal\"\narchitecture = \"x86_64\"\n"
        )
        .as_bytes(),
    );

    let err = format!("{:#}", Lock::build(&cluster, resolutions).unwrap_err());
    assert!(err.contains("dev-4"), "{err}");
    assert!(err.contains("cluster seed"), "{err}");
}

/// A sealed file's audience is its placement: the hosts whose selections carry
/// it, derived by the walk. A `~` placement needs a user to carry it, so the
/// host that declares none is outside it — and the repo-wide reading a seal is
/// written against agrees with the lock's own.
#[test]
fn a_secrets_audience_is_its_placement() {
    let lock = author(&fixture());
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

    let repo = Cluster::all(&tests().join("fixture")).expect("the repo's clusters");
    let dev = repo
        .iter()
        .find(|c| c.name() == &name("dev"))
        .expect("the dev cluster");
    assert_eq!(
        dev.audience("users/dyl/home/.config/git/credentials.secret")
            .unwrap(),
        BTreeSet::from([name("dev-3")])
    );
    assert_eq!(
        dev.audience("settings/tuning/root/var/lib/secrets/token.secret")
            .unwrap(),
        BTreeSet::from([name("dev-3"), name("local-server")])
    );
}

/// The sealed table is the rewrap's, and it covers the audience exactly: a
/// blob per host that carries the file, opening with that host's seed alone.
/// A table that names a host outside the audience and one that leaves a host
/// of it unsealed are both refused.
#[test]
fn the_sealed_table_covers_its_audience_exactly() {
    let cluster = fixture();
    let lock = author(&cluster);
    let seed = seed().child(cluster.name());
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
    let audience = cluster.audience(src).expect("the audience");
    for (host, blob) in secrets::rewrap(&seed, &audience, &intake) {
        assert_eq!(
            *secrets::open(&seed.child(&host).secret_key(), blob.as_bytes()).expect("the blob"),
            intake
        );
        assert!(secrets::open(&seed.secret_key(), blob.as_bytes()).is_err());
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

/// The spec is the composition: modules and packages in selection order,
/// placements resolved onto the users that carry them with ownership from
/// tree position, each user's home persisted, and the services this host runs.
#[test]
fn the_spec_is_the_composition() {
    let lock = author(&fixture());
    let spec: serde_json::Value =
        serde_json::from_str(&lock.to_spec(&name("dev-3")).unwrap()).unwrap();

    assert_eq!(spec["system"], "aarch64-linux");
    assert_eq!(spec["location"], "metal");
    assert_eq!(spec["nixpkgs"]["type"], "github");
    assert_eq!(spec["nixpkgs"]["rev"], pins().nixpkgs.rev);
    assert_eq!(
        spec["modules"],
        serde_json::json!([
            "features/base/firewall.nix",
            "features/base/openssh.nix",
            "features/shell/tmux.nix",
            "features/shell/zsh",
            "settings/tuning",
            "users/dyl"
        ])
    );
    assert_eq!(spec["packages"], serde_json::json!(["eza", "zsh"]));
    assert_eq!(spec["persist"], serde_json::json!(["/home/dyl"]));
    assert_eq!(spec["services"]["log"], true);
    assert_eq!(spec["services"].get("builder"), None);

    // A `~` placement lands in the carrying user's home, owned by them; the
    // ancestors it creates there are theirs alone.
    let zshrc = spec["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["src"] == "features/shell/zsh/home/.zshrc")
        .expect("the placed .zshrc");
    assert_eq!(zshrc["dst"], "/home/dyl/.zshrc");
    assert_eq!(zshrc["owner"], "dyl");
    assert_eq!(zshrc["group"], "users");

    let credentials = spec["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["dst"] == "/home/dyl/.config/git/credentials")
        .expect("the placed credentials");
    assert_eq!(credentials["secret"], true);
    assert_eq!(
        credentials["dirs"],
        serde_json::json!([
            { "path": "/home/dyl/.config", "mode": "0700" },
            { "path": "/home/dyl/.config/git", "mode": "0700" }
        ])
    );

    // The other host: the cloud location as the provider wrote it, no users
    // and so no home placements, and the services it alone runs.
    let other: serde_json::Value =
        serde_json::from_str(&lock.to_spec(&name("local-server")).unwrap()).unwrap();
    assert_eq!(other["location"]["cloud"], "gcp");
    assert_eq!(other["location"]["disk-gb"], "40");
    assert_eq!(other["persist"], serde_json::json!([]));
    assert_eq!(other["services"]["log"], false);
    assert_eq!(other["services"]["object"]["grace-days"], 30);
    assert_eq!(other["services"]["builder"]["jobs"], 2);
    assert_eq!(
        other["services"]["builder"]["systems"],
        serde_json::json!(["aarch64-linux", "x86_64-linux"]),
        "the builder emulates every system the cluster names"
    );
    assert!(
        other["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["owner"] == "root"),
        "a host with no users carries no home placement"
    );
}

/// The spec is a value before it is a document: what composes reads the
/// fields, and `to_spec` renders that same value.
#[test]
fn the_spec_is_a_value_the_consumer_reads() {
    let lock = author(&fixture());
    let host = name("dev-3");
    let spec = lock.spec(&host).expect("the host's spec");
    assert_eq!(spec.host, &host);
    assert_eq!(spec.system, "aarch64-linux");
    assert_eq!(spec.nixpkgs.rev, pins().nixpkgs.rev);
    assert!(spec.packages.contains("zsh"));
    assert_eq!(spec.persist, ["/home/dyl"]);
    assert_eq!(
        spec.files.iter().filter(|file| file.secret).count(),
        2,
        "the host carries both sealed files"
    );
    assert!(lock.spec(&name("ghost")).is_err());
}

/// A destination takes one source: two selections placing the same file on one
/// host is refused where the two are composed.
#[test]
fn a_destination_placed_twice_is_refused() {
    let repo = scratch();
    let cluster = open(&repo.path().join("clusters/dev"));
    write(
        repo.path(),
        "features/base/home/.zshrc",
        b"export EDITOR=vi\n",
    );
    let err = format!("{:#}", author_err(&cluster));
    assert!(err.contains("/home/dyl/.zshrc"), "{err}");
    assert!(err.contains("placed twice"), "{err}");
}

fn author_err(cluster: &Cluster) -> anyhow::Error {
    Lock::build(cluster, resolutions(cluster)).expect_err("build refuses")
}

/// A selection a root does not hold is refused by name, and so is a lock whose
/// host names a selection the lock never walked.
#[test]
fn a_selection_no_root_holds_is_refused() {
    let repo = scratch();
    let cluster = open(&repo.path().join("clusters/dev"));
    let declaration = fs::read_to_string(cluster.dir().join("cluster.toml")).unwrap();
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        declaration
            .replace(
                "features     = [\"base\", \"shell\"]",
                "features     = [\"ghost\"]",
            )
            .as_bytes(),
    );
    let err = format!("{:#}", author_err(&cluster));
    assert!(err.contains("features/ghost"), "{err}");
    assert!(err.contains("host `dev-3`"), "{err}");
}

/// A key the grammar does not name is drift or a hand edit, and both refuse;
/// so does a lock another grammar version wrote.
#[test]
fn the_parse_refuses_what_the_grammar_does_not_name() {
    let rendered = author(&fixture()).to_string();
    for (context, patched) in [
        (
            "an unknown key",
            format!("{rendered}\ntree = \"sha256-0\"\n"),
        ),
        (
            "an unknown host key",
            rendered.replace("[hosts.dev-3]", "[hosts.dev-3]\nimage = \"belmont-dev-3\""),
        ),
        (
            "an unknown selection key",
            rendered.replace("[features.shell]", "[features.shell]\nmode = \"0644\""),
        ),
        (
            "another version",
            rendered.replace("version = 1", "version = 2"),
        ),
        (
            "a service on no host the lock names",
            rendered.replace("hosts = [\"dev-3\"]", "hosts = [\"ghost\"]"),
        ),
    ] {
        let err = Lock::parse(&patched).expect_err(context);
        assert!(!format!("{err:#}").is_empty(), "{context}");
    }
}
