//! The crate against a real tree: `tests/fixture/` is a data repo, and the
//! lock and specs authoring writes from it are committed beside it. Every test
//! here goes through the public surface — `Cluster`, build, `Cluster::lock`,
//! `Cluster::sealed`, `Display`, `Eq`, `spec`/`to_spec`, `digest`, `to_topology`,
//! `audience` — which is the whole of what a consumer sees. `BLESS=1`
//! re-authors the committed specs; `cluster.lock` and the blobs beside it are
//! the secrets suite's to write, because the sealed table is derived from the
//! tree with a seed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use identity::{Name, Seed};
use lock::{
    Belmont, Cluster, Destination, Hash, Lock, Nixpkgs, Pins, Resolutions, Rev, Root, RootName,
};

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
            rev: rev("0000000000000000000000000000000000000000"),
        },
        nixpkgs: Nixpkgs {
            rev: rev("e4bae1bd10c9c57b2cf517953ab70060a828ee6f"),
            hash: "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=".into(),
        },
    }
}

fn rev(text: &str) -> Rev {
    text.parse().expect("a revision")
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
    Resolutions::derive(&seed().child(cluster.name()), cluster, pins(), sealed())
        .expect("the resolutions")
}

/// The sealed table the fixture's lock carries, lifted from the committed
/// document through the one verification. The seal is deterministic, so the
/// table moves only when a `.secret`'s bytes or audience move — the secrets
/// suite blesses it through the real rewrap, and this suite carries it. A
/// committed lock that no longer verifies is a regression in the grammar, so
/// it fails here under its own name rather than reappearing as a fixture that
/// moved.
fn sealed() -> BTreeMap<String, BTreeMap<Name, Hash>> {
    fixture()
        .read_lock()
        .expect("the committed lock verifies")
        .to_resolutions()
        .sealed
}

/// A scratch repo whose `cluster.lock` is `text`, read back through the one
/// verification — the only way into a `Lock` that authoring did not write.
fn reread(text: &str) -> anyhow::Result<Lock> {
    let repo = scratch();
    write(repo.path(), "clusters/dev/cluster.lock", text.as_bytes());
    open(&repo.path().join("clusters/dev")).read_lock()
}

/// The specs, as authoring writes them — the documents this suite commits
/// beside the fixture, which `BLESS=1` writes — and the committed lock held to
/// the same authoring and re-built by verification, which is the same call with
/// the seed left out.
#[test]
fn the_committed_documents_are_what_authoring_writes() {
    let cluster = fixture();
    let lock = author(&cluster);

    for host in lock.hosts().keys() {
        let path = tests().join("spec").join(format!("{host}.json"));
        let authored = lock.to_spec(host).expect("the host's spec") + "\n";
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
    let committed = cluster.read_lock().expect("the committed lock verifies");
    assert_eq!(committed, lock);
    assert_eq!(
        Lock::build(&cluster, committed.to_resolutions()).expect("build"),
        committed
    );
}

/// The rendering is the grammar, and it reads back through the committed
/// document to the lock that wrote it.
#[test]
fn the_lock_survives_its_own_rendering() {
    let lock = author(&fixture());
    let rendered = lock.to_string();
    assert_eq!(reread(&rendered).expect("the rendering reads back"), lock);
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
    assert_eq!(shell.files[0].path.to_string(), "~/.zshrc");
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
    assert_eq!(sealed.path.to_string(), "/var/lib/secrets/token");
    // A destination reads back from the string it renders to.
    assert_eq!(
        sealed.path,
        "/var/lib/secrets/token".parse::<Destination>().unwrap()
    );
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
    let err = format!("{:#}", cluster.read_lock().unwrap_err());
    assert!(
        err.contains("is not the lock this declaration and tree author"),
        "{err}"
    );
}

/// The digest is what a host builds from: the spec it composes and the content
/// of every selection it names. A byte moved in a selection moves the digest
/// of the hosts that name it and holds every other host's. The pins ride the
/// spec, so a moved pin lands in the same field and needs no case of its own.
#[test]
fn a_moved_byte_moves_the_digest_of_the_hosts_that_name_it() {
    let repo = scratch();
    let cluster = open(&repo.path().join("clusters/dev"));
    let before = author(&cluster);
    write(
        repo.path(),
        "features/shell/zsh/home/.zshrc",
        b"export EDITOR=vi\n",
    );
    let after = author(&cluster);

    let digest = |lock: &Lock, host: &str| lock.digest(&name(host)).expect("the digest");
    assert_ne!(digest(&before, "dev-3"), digest(&after, "dev-3"));
    assert_eq!(
        digest(&before, "local-server"),
        digest(&after, "local-server"),
        "a host's digest covers what that host builds from"
    );
    assert!(before.digest(&name("ghost")).is_err());
}

/// The belmont pin is a build input of every host: compose evaluates from that
/// revision, so a bump moves the whole cluster's digests and the builder
/// rebuilds under the new evaluator.
#[test]
fn a_moved_belmont_pin_moves_every_hosts_digest() {
    let cluster = fixture();
    let before = author(&cluster);
    let mut bumped = resolutions(&cluster);
    bumped.belmont.rev = rev("1111111111111111111111111111111111111111");
    let after = Lock::build(&cluster, bumped).expect("build");

    for host in before.hosts().keys() {
        assert_ne!(
            before.digest(host).expect("the digest"),
            after.digest(host).expect("the digest"),
            "{host}"
        );
    }
}

/// The fixture's build inputs, pinned: the digest is a value the builder
/// compares revisions by, so what enters it is stated here.
#[test]
fn the_fixture_states_the_build_input_of_each_host() {
    let lock = author(&fixture());
    for (host, digest) in [
        (
            "dev-3",
            "blake3-1c261284e9d270171eddadb9916617ed4408aeccfbe34f5b9718dff8808ce3bc",
        ),
        (
            "local-server",
            "blake3-d119ead0a504e75ce82671da6df2bee9d3c5763bf3cc4e7b2d7e1ba5ee6ae0d0",
        ),
    ] {
        assert_eq!(
            lock.digest(&name(host)).expect("the digest").to_string(),
            digest
        );
    }
}

/// A sealed file's audience is its placement, and the declaration reads it the
/// way the walk does: `Cluster::audience` agrees with the committed lock for
/// every secret the fixture carries. No seed enters — an audience is derived
/// from the tree, never from a seal.
#[test]
fn the_committed_audience_is_the_declarations() {
    let cluster = fixture();
    let lock = cluster.read_lock().expect("the committed lock verifies");
    assert!(!lock.secrets().is_empty(), "the fixture carries secrets");
    for secret in lock.secrets() {
        assert_eq!(
            cluster.read_audience(&secret.src).expect("the audience"),
            secret.audience.iter().cloned().collect::<BTreeSet<_>>(),
            "{}: the two pipelines share the rule",
            secret.src
        );
    }
}

/// A lock that names a blob nowhere committed refuses to verify, and so does
/// one whose blob no longer hashes to the address it is committed under: the
/// bytes are the check, because opening a blob needs a seed and verification
/// has none by design.
#[test]
fn a_lock_whose_blob_is_absent_or_damaged_refuses_to_verify() {
    for (context, damage, named) in [
        (
            "an absent blob",
            (|path: &Path| fs::remove_file(path).expect("removing the blob")) as fn(&Path),
            "no blob is committed",
        ),
        (
            "a damaged blob",
            |path: &Path| fs::write(path, b"not the sealed bytes").expect("damaging the blob"),
            "is addressed as",
        ),
    ] {
        let repo = scratch();
        let cluster = open(&repo.path().join("clusters/dev"));
        let blob = fs::read_dir(repo.path().join("clusters/dev/secrets"))
            .expect("the committed blobs")
            .next()
            .expect("a committed blob")
            .expect("a blob entry")
            .path();
        damage(&blob);

        let err = format!("{:#}", cluster.read_lock().expect_err(context));
        assert!(err.contains(named), "{context}: {err}");
        assert!(err.contains("the lock seals"), "{context}: {err}");
    }
}

/// `sealed` is the one reading of a committed blob: it answers with the bytes
/// the address stands for, and refuses anything else.
#[test]
fn a_blob_reads_back_by_its_address() {
    let cluster = fixture();
    for secret in cluster
        .read_lock()
        .expect("the committed lock verifies")
        .secrets()
    {
        for hash in secret.sealed.values() {
            let bytes = cluster.read_sealed(*hash).expect("the committed blob");
            assert_eq!(Hash::of(&bytes), *hash, "{}", secret.src);
        }
    }
    let err = format!(
        "{:#}",
        cluster.read_sealed(Hash::of(b"nothing")).unwrap_err()
    );
    assert!(err.contains("no blob is committed at"), "{err}");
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
    let topology = lock.to_topology();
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
    let resolutions = author(&cluster).to_resolutions();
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
    assert_eq!(spec["nixpkgs"]["rev"], pins().nixpkgs.rev.as_str());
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
    assert_eq!(*spec.nixpkgs.rev, pins().nixpkgs.rev);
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
    assert!(err.contains("`ghost`"), "{err}");
    assert!(err.contains("features/"), "{err}");
    assert!(err.contains("host `dev-3`"), "{err}");
}

/// A key the grammar does not name is drift or a hand edit, and both refuse;
/// so does a lock another grammar version wrote.
#[test]
fn the_grammar_refuses_what_it_does_not_name() {
    let rendered = author(&fixture()).to_string();
    for (context, patched, named) in [
        (
            "an unknown key",
            format!("{rendered}\ntree = \"sha256-0\"\n"),
            "tree",
        ),
        (
            "an unknown host key",
            rendered.replace("[hosts.dev-3]", "[hosts.dev-3]\nimage = \"belmont-dev-3\""),
            "image",
        ),
        (
            "an unknown selection key",
            rendered.replace("[features.shell]", "[features.shell]\nmode = \"0644\""),
            "mode",
        ),
        (
            "another version",
            rendered.replace("version = 1", "version = 2"),
            "version 2",
        ),
        (
            "a service on no host the lock names",
            rendered.replace("hosts = [\"dev-3\"]", "hosts = [\"ghost\"]"),
            "ghost",
        ),
        (
            "root as a user",
            rendered.replace("users    = [\"dyl\"]", "users    = [\"root\"]"),
            "is not a user",
        ),
    ] {
        let err = format!("{:#}", reread(&patched).expect_err(context));
        assert!(err.contains(named), "{context}: {err}");
    }
}
