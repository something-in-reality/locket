//! The crate against a real tree: `tests/fixture/` is a data repo, and the
//! lock and build inputs authoring writes from it are committed beside it.
//! Every test here goes through the public surface: `Cluster`, build,
//! `Cluster::lock`, `Cluster::read_sealed`, `render`, `Eq`,
//! `spec`/`input`/`render_input`, `digest`, `to_topology` and `audience`, which
//! is the whole of what a consumer sees. `BLESS=1` re-authors the build inputs;
//! `cluster.lock` and the blobs beside it are the secrets suite's to write,
//! because the sealed table is derived from the tree with a seed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use identity::{Name, Seed};
use lock::{
    Belmont, Cluster, Destination, Error, Lock, Nixpkgs, Pins, Resolutions, Root, RootName,
};
use protocol::{Hash, Rev};

// A refusal and its causes, as `tracing` renders one.
fn chain(error: &dyn std::error::Error) -> String {
    std::iter::successors(Some(error), |e| e.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}

// The root of trust the fixture is minted from. Fixed, so the cards the
// committed lock carries are stable; a seed's one entry is a file, and this
// is that file.
fn seed() -> Seed<identity::Root> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("seed.key");
    fs::write(&path, "07".repeat(32)).expect("writing the seed");
    Seed::<identity::Root>::load(&path).expect("loading the seed")
}

// The pins a verb resolves and hands to authoring. Fixed for the same reason
// as the seed: the committed lock moves when the tree moves, and never
// otherwise.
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

// The committed fixture's cluster.
fn fixture() -> Cluster {
    open(&tests().join("fixture/clusters/dev"))
}

// The cluster at `dir`: the one path every verb takes.
fn open(dir: &Path) -> Cluster {
    Cluster::open(dir).expect("the cluster")
}

// The fixture copied into a tempdir, for the tests that move the tree.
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

// Author the cluster's lock: the cards from the seed, everything else from
// the declaration and the tree.
fn author(cluster: &Cluster) -> Lock {
    Lock::build(cluster, resolutions(cluster)).expect("build")
}

// The resolutions authoring mints for the cluster.
fn resolutions(cluster: &Cluster) -> Resolutions {
    Resolutions::derive(&seed().child(cluster.name()), cluster, pins(), sealed())
        .expect("the resolutions")
}

// The sealed table the fixture's lock carries, lifted from the committed
// document through the one verification. The seal is deterministic, so the
// table moves only when a `.secret`'s bytes or audience move. The secrets
// suite blesses it through the real rewrap, and this suite carries it. A
// committed lock that no longer verifies is a regression in the grammar, so
// it fails here under its own name rather than reappearing as a fixture that
// moved.
fn sealed() -> BTreeMap<String, BTreeMap<Name, Hash>> {
    fixture()
        .lock()
        .expect("the committed lock verifies")
        .to_resolutions()
        .sealed
}

// A scratch repo whose `cluster.lock` is `text`, read back through the one
// verification: the only way into a `Lock` that authoring did not write.
fn reread(text: &str) -> Result<Lock, Error> {
    let repo = scratch();
    write(repo.path(), "clusters/dev/cluster.lock", text.as_bytes());
    open(&repo.path().join("clusters/dev")).lock()
}

// `BLESS=1` writes the documents this suite commits beside the fixture.
// Verification re-builds the committed lock through the same authoring call
// with the seed left out.
//
// The committed document is `Lock::render_input` indented for review: the bytes
// the digest hashes and nix evaluates, read back and laid out, so the fixture
// is a function of the document that carries identity rather than a second
// rendering of the same value.
#[test]
fn committed_documents_are_what_authoring_writes() {
    let cluster = fixture();
    let lock = author(&cluster);

    for host in lock.hosts().keys() {
        let path = tests().join("input").join(format!("{host}.json"));
        let hashed = lock.render_input(host).expect("the host's build input");
        let authored = serde_json::to_string_pretty(
            &serde_json::from_str::<serde_json::Value>(&hashed).expect("the rendering reads back"),
        )
        .expect("indenting the build input")
            + "\n";
        if std::env::var_os("BLESS").is_some() {
            fs::create_dir_all(path.parent().expect("a directory")).expect("the directory");
            fs::write(&path, &authored).expect("blessing");
        }
        let committed =
            fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
        assert_eq!(
            committed,
            authored,
            "{} is not what authoring writes; BLESS=1 re-authors it after an intentional change",
            path.display()
        );
    }

    // Verification lifts the resolutions from the committed lock and builds
    // again. No seed enters, and `Eq` is the whole of the check.
    let committed = cluster.lock().expect("the committed lock verifies");
    assert_eq!(committed, lock);
    assert_eq!(
        Lock::build(&cluster, committed.to_resolutions()).expect("build"),
        committed
    );
}

#[test]
fn lock_survives_its_own_rendering() {
    let lock = author(&fixture());
    let rendered = lock.render().expect("the lock renders");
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

#[test]
fn lock_states_the_walk() {
    let lock = author(&fixture());
    let shell = &lock.selections(Root::Features)[&selection("shell")];
    assert_eq!(
        shell.modules,
        ["features/shell/tmux.nix", "features/shell/zsh"]
    );
    assert_eq!(shell.packages, ["eza", "zsh"]);
    assert_eq!(shell.files.len(), 1);
    assert_eq!(shell.files[0].destination.to_string(), "~/.zshrc");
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
    assert_eq!(sealed.destination.to_string(), "/var/lib/secrets/token");
    // A destination reads back from the string it renders to.
    assert_eq!(
        sealed.destination,
        "/var/lib/secrets/token".parse::<Destination>().unwrap()
    );
}

#[test]
fn selections_hash_is_its_content() {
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
    let err = chain(&cluster.lock().unwrap_err());
    assert!(
        err.contains("is not the lock this declaration and tree author"),
        "{err}"
    );
}

// The digest is the spec a host composes plus the content of every selection it
// names. The pins ride the spec, so a moved pin lands in the same field and
// needs no case of its own.
#[test]
fn moved_byte_moves_the_digest_of_the_hosts_that_name_it() {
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

// A rotation re-seals, and a re-seal moves the blob's address. The address is
// how the composition reaches the ciphertext, so a rotated secret is a
// different closure for every host that carries it and an unchanged one for
// every host that does not.
#[test]
fn rotated_seal_moves_the_digest_of_its_audience() {
    const SRC: &str = "users/dyl/home/.config/git/credentials.secret";

    let cluster = fixture();
    let before = author(&cluster);
    let mut rotated = resolutions(&cluster);
    rotated
        .sealed
        .get_mut(SRC)
        .expect("the fixture seals it")
        .insert(name("dev-3"), Hash::new(b"the re-sealed bytes"));
    let after = Lock::build(&cluster, rotated).expect("build");

    let digest = |lock: &Lock, host: &str| lock.digest(&name(host)).expect("the digest");
    assert_ne!(digest(&before, "dev-3"), digest(&after, "dev-3"));
    assert_eq!(
        digest(&before, "local-server"),
        digest(&after, "local-server"),
        "a host that does not carry the secret builds the same closure"
    );
}

// compose evaluates from the belmont pin's revision, so a bump moves the whole
// cluster's digests and the builder rebuilds under the new evaluator.
#[test]
fn moved_belmont_pin_moves_every_hosts_digest() {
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

// The topology reaches nix in the build input and the composition renders it
// into the daemon's config file, so it is in the closure and must be in the
// digest: a relocated log is an ordinary deploy, rather than every otherwise
// unchanged host staying pinned to a closure naming the old endpoint.
#[test]
fn moved_service_placement_moves_every_hosts_digest() {
    let repo = scratch();
    let cluster = open(&repo.path().join("clusters/dev"));
    let before = author(&cluster);
    let declaration = fs::read_to_string(cluster.dir().join("cluster.toml")).unwrap();
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        declaration
            .replace(
                r#"log     = { hosts = ["dev-3"] }"#,
                r#"log     = { hosts = ["local-server"] }"#,
            )
            .as_bytes(),
    );
    let after = author(&cluster);

    assert_ne!(before.to_topology(), after.to_topology());
    for host in before.hosts().keys() {
        assert_ne!(
            before.digest(host).expect("the digest"),
            after.digest(host).expect("the digest"),
            "{host}"
        );
    }
}

// The digest is well defined because every collection the build input renders
// is ordered: `Vec`, `BTreeSet`, `BTreeMap`. A `HashMap` or `HashSet` added to
// the input renders in the order of the instance that holds it, so the same
// declaration would hash two ways and two hosts with different declarations
// could share a digest. Each render below builds the input afresh, so an
// unordered collection shows up here rather than in a cluster rebuilding
// itself.
#[test]
fn build_input_renders_one_way() {
    let lock = author(&fixture());
    for host in lock.hosts().keys() {
        let once = lock.render_input(host).expect("the build input");
        for _ in 0..64 {
            assert_eq!(
                lock.render_input(host).expect("the build input"),
                once,
                "{host}"
            );
        }
    }
}

// The digest is a value the builder compares revisions by, so what enters it is
// stated here.
#[test]
fn fixture_states_the_build_input_of_each_host() {
    let lock = author(&fixture());
    for (host, digest) in [
        (
            "dev-3",
            "blake3-096ce1985aef09e342442aee03de3a7cd6bcadfa1dbd3d524613c1444329cb2a",
        ),
        (
            "local-server",
            "blake3-9dc1cedf4b598cdb02c681a031fcdeb9c1bc1f63ab53eb4f23aff2a939528ca0",
        ),
    ] {
        assert_eq!(
            lock.digest(&name(host)).expect("the digest").to_string(),
            digest
        );
    }
}

// No seed enters. An audience is derived from the tree, never from a seal.
#[test]
fn committed_audience_is_the_declarations() {
    let cluster = fixture();
    let lock = cluster.lock().expect("the committed lock verifies");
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

// The bytes are the check, because opening a blob needs a seed and verification
// has none by design.
#[test]
fn lock_whose_blob_is_absent_or_damaged_refuses_to_verify() {
    for (context, damage, named) in [
        (
            "an absent blob",
            (|path: &Path| fs::remove_file(path).expect("removing the blob")) as fn(&Path),
            "No such file or directory",
        ),
        (
            "a damaged blob",
            |path: &Path| fs::write(path, b"not the sealed bytes").expect("damaging the blob"),
            "expected the blob at",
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

        let err = chain(&cluster.lock().expect_err(context));
        assert!(err.contains(named), "{context}: {err}");
        assert!(
            err.contains(&blob.display().to_string()),
            "{context}: {err}"
        );
    }
}

#[test]
fn blob_reads_back_by_its_address() {
    let cluster = fixture();
    for secret in cluster
        .lock()
        .expect("the committed lock verifies")
        .secrets()
    {
        for hash in secret.sealed.values() {
            let bytes = cluster.read_sealed(*hash).expect("the committed blob");
            assert_eq!(Hash::new(&bytes), *hash, "{}", secret.src);
        }
    }
    let err = chain(&cluster.read_sealed(Hash::new(b"nothing")).unwrap_err());
    assert!(err.contains("No such file or directory"), "{err}");
    assert!(err.contains("/secrets/blake3-"), "{err}");
}

#[test]
fn cards_are_the_seeds_and_the_topology_is_the_cards() {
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

#[test]
fn host_without_a_card_names_the_seed_that_mints_one() {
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

    let err = chain(&Lock::build(&cluster, resolutions).unwrap_err());
    assert!(err.contains("dev-4"), "{err}");
    assert!(err.contains("identity card"), "{err}");
}

#[test]
fn spec_is_the_composition() {
    let lock = author(&fixture());
    let input: serde_json::Value =
        serde_json::from_str(&lock.render_input(&name("dev-3")).unwrap()).unwrap();
    let spec = &input["spec"];

    assert_eq!(spec["system"], "aarch64-linux");
    assert_eq!(spec["location"], "metal");
    assert_eq!(spec["nixpkgs"]["type"], "github");
    assert_eq!(spec["nixpkgs"]["rev"], pins().nixpkgs.rev.to_string());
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
    assert_eq!(zshrc["path"], "/home/dyl/.zshrc");
    assert_eq!(zshrc["owner"], "dyl");
    assert_eq!(zshrc["group"], "users");
    assert_eq!(zshrc.get("blob"), None, "a placed file carries no seal");

    let credentials = spec["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "/home/dyl/.config/git/credentials")
        .expect("the placed credentials");
    assert_eq!(credentials["mode"], "0600");
    assert_eq!(
        credentials["blob"],
        "blake3-68d423dc5aad8b231d177f22df5677c182a344bd30502266bcc2a063c9ca0b25",
        "the blob the composition reads the ciphertext at rides the input"
    );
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
        serde_json::from_str(&lock.render_input(&name("local-server")).unwrap()).unwrap();
    let other = &other["spec"];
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

#[test]
fn spec_is_a_value_the_consumer_reads() {
    let lock = author(&fixture());
    let host = name("dev-3");
    let spec = lock.spec(&host).expect("the host's spec");
    assert_eq!(spec.host, &host);
    assert_eq!(spec.system, "aarch64-linux");
    assert_eq!(*spec.nixpkgs.rev, pins().nixpkgs.rev);
    assert!(spec.packages.contains("zsh"));
    assert_eq!(spec.persist, ["/home/dyl"]);
    assert_eq!(
        spec.files
            .iter()
            .filter(|file| file.sealed.is_some())
            .count(),
        2,
        "the host carries both sealed files"
    );
    assert!(lock.spec(&name("ghost")).is_err());
}

// The composition writes one record per sealed placement: the lock's own
// rendering with the two keys nix adds, where the plaintext lands and where
// the ciphertext sits. `protocol::Sealed` is what the daemon reads it back as,
// so the placement grammar is stated once and a field renamed on either side
// fails here rather than on a host that cannot open a secret.
#[test]
fn sealed_placement_reads_back_as_the_daemon_reads_it() {
    let lock = author(&fixture());
    let host = name("dev-3");
    let spec = lock.spec(&host).expect("the host's spec");
    let placed = spec
        .files
        .iter()
        .find(|file| file.path == "/var/lib/secrets/token")
        .expect("the sealed placement");

    let mut record = serde_json::to_value(placed).expect("the lock's rendering");
    let composed = record.as_object_mut().expect("a record");
    composed.insert(
        "opened".into(),
        format!("/run/belmont-secrets{}", placed.path).into(),
    );
    composed.insert("envelope".into(), "/nix/store/aaaa-source".into());

    let sealed: protocol::Sealed = serde_json::from_value(record).expect("the daemon reads it");
    assert_eq!(sealed.src, placed.src);
    assert_eq!(sealed.owner, placed.owner);
    assert_eq!(sealed.group, placed.group);
    assert_eq!(sealed.mode, 0o600);
    assert_eq!(
        sealed.opened,
        Path::new("/run/belmont-secrets/var/lib/secrets/token")
    );
    assert_eq!(sealed.envelope, Path::new("/nix/store/aaaa-source"));
}

#[test]
fn destination_placed_twice_is_refused() {
    let repo = scratch();
    let cluster = open(&repo.path().join("clusters/dev"));
    write(
        repo.path(),
        "features/base/home/.zshrc",
        b"export EDITOR=vi\n",
    );
    let err = chain(&author_err(&cluster));
    assert!(err.contains("/home/dyl/.zshrc"), "{err}");
    assert!(err.contains("expected one source"), "{err}");
}

fn author_err(cluster: &Cluster) -> Error {
    Lock::build(cluster, resolutions(cluster)).expect_err("build refuses")
}

#[test]
fn selection_no_root_holds_is_refused() {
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
    let err = chain(&author_err(&cluster));
    assert!(err.contains("`ghost`"), "{err}");
    assert!(err.contains("features/"), "{err}");
    assert!(err.contains("host `dev-3`"), "{err}");
}

// A key the grammar does not name is drift or a hand edit, and both refuse. So
// does a lock another grammar version wrote.
#[test]
fn grammar_refuses_what_it_does_not_name() {
    let rendered = author(&fixture()).render().expect("the lock renders");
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
            "expected a user name",
        ),
    ] {
        let err = chain(&reread(&patched).expect_err(context));
        assert!(err.contains(named), "{context}: {err}");
    }
}
