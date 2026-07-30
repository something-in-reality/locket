//! The one reader against a real tree: arrange a data repo on disk, resolve
//! it, assert the lock that comes out — and hold the committed compose
//! fixture to be exactly the lock resolve authors, so the Rust that writes
//! the interface and the Nix that reads it are tested against one artifact.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use palm::resolve::Pins;
use protocol::Lock;
use protocol::lock::{NixpkgsPin, Placement, TreePin};

fn nixpkgs() -> NixpkgsPin {
    NixpkgsPin::github(
        "nixos-unstable".into(),
        "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".into(),
        "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=".into(),
    )
}

fn pins() -> Pins {
    Pins {
        nixpkgs: nixpkgs(),
        tree: TreePin::of("sha256-0000000000000000000000000000000000000000000=".into()),
        images: BTreeMap::new(),
    }
}

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("creating fixture dirs");
    }
    fs::write(path, body).expect("writing fixture file");
}

fn fixture(root: &Path) {
    write(
        root,
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        nixpkgs = "nixos-unstable"
        repo = "https://github.com/012-dev/fixture.git"

        [cluster.services]
        log = { hosts = ["a"] }

        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        features = ["dev", "shell"]
        settings = ["base"]
        users = ["dyl"]
        "#,
    );
    write(root, "features/dev/default.nix", "{ }\n");
    // Grouped feature: a home tree below a feature subdir fans to humans.
    write(root, "features/dev/git/home/.gitconfig", "[user]\n");
    write(root, "features/shell/zsh/home/.zshrc", "z\n");
    write(root, "settings/base/default.nix", "{ }\n");
    write(root, "settings/base/root/etc/issue", "012\n");
    write(
        root,
        "settings/base/root/var/lib/secrets/token.secret",
        "sealed\n",
    );
    write(root, "users/dyl/default.nix", "{ }\n");
    write(root, "users/dyl/home/.config/git/identity", "[]\n");
}

fn resolve(root: &Path) -> palm::resolve::Resolved {
    palm::resolve::resolve(&root.join("clusters/dev"), pins()).expect("resolve")
}

#[test]
fn resolve_projects_a_cluster() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());

    let resolved = resolve(repo.path());
    let lock = &resolved.lock;
    assert_eq!(lock.cluster, "dev");
    assert_eq!(lock.log_hosts(), ["a"]);

    let host = &lock.hosts["a"];
    // The double is derived; the manifest declared the architecture alone.
    assert_eq!(host.system, "aarch64-linux");
    assert_eq!(host.placement, Placement::Metal);
    assert_eq!(host.features, ["dev", "shell"]);
    assert_eq!(host.settings, ["base"]);
    assert_eq!(host.users, ["dyl"]);

    let dsts: Vec<&str> = host.files.iter().map(|f| f.dst.as_str()).collect();
    assert_eq!(
        dsts,
        [
            "/home/dyl/.gitconfig",           // features/dev, fanned to the human
            "/home/dyl/.zshrc",               // features/shell
            "/etc/issue",                     // settings/base root tree
            "/var/lib/secrets/token",         // the secret, suffix off
            "/home/dyl/.config/git/identity", // users/dyl home tree
        ]
    );
    let token = host
        .files
        .iter()
        .find(|f| f.dst.ends_with("token"))
        .unwrap();
    assert!(token.secret);
    assert_eq!(token.src, "settings/base/root/var/lib/secrets/token.secret");
}

#[test]
fn a_double_placement_is_refused_by_name() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    // A second selection landing the same destination.
    write(repo.path(), "features/shell/git/home/.gitconfig", "[]\n");

    let err = palm::resolve::resolve(&repo.path().join("clusters/dev"), pins())
        .expect_err("resolve should refuse");
    let err = format!("{err:#}");
    assert!(err.contains("/home/dyl/.gitconfig"), "{err}");
    assert!(err.contains("placed twice"), "{err}");
}

#[test]
fn a_selection_outside_the_vocabulary_is_refused() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        nixpkgs = "nixos-unstable"
        repo = "https://github.com/012-dev/fixture.git"
        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        features = ["ghost"]
        "#,
    );

    let err = palm::resolve::resolve(&repo.path().join("clusters/dev"), pins())
        .expect_err("resolve should refuse");
    assert!(format!("{err:#}").contains("ghost"), "{err:#}");
}

#[test]
fn an_embedded_host_composes_nothing() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        nixpkgs = "nixos-unstable"
        repo = "https://github.com/012-dev/fixture.git"
        [embedded.hosts]
        esp32-1 = { placement = "metal", architecture = "xtensa" }
        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        users = ["dyl"]
        "#,
    );

    let resolved = resolve(repo.path());
    assert_eq!(
        resolved.lock.hosts.len(),
        1,
        "the reserved slot stays inert"
    );
    assert!(resolved.lock.hosts.contains_key("a"));
}

/// The committed compose fixture is the lock resolve authors from the
/// committed fixture tree — the same artifact the `lock-composes` gate
/// interprets, so the two expressions of the interface meet in one file.
/// The tree pin is re-derived here, which also holds the committed hash to
/// the committed tree. `BLESS=1` re-authors the fixture after an
/// intentional change to either side.
#[test]
fn the_compose_fixture_is_the_lock_resolve_authors() {
    let fixture: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", "compose"]
        .iter()
        .collect();
    let resolved = palm::resolve::resolve(
        &fixture.join("clusters/fixture"),
        Pins {
            nixpkgs: nixpkgs(),
            tree: builder::store::pin_tree(&fixture).expect("pin the fixture tree"),
            images: BTreeMap::new(),
        },
    )
    .expect("resolve the fixture");

    if std::env::var_os("BLESS").is_some() {
        resolved.commit().expect("bless the fixture lock");
    }
    let committed = fs::read_to_string(fixture.join("clusters/fixture/cluster.lock"))
        .expect("the committed fixture lock");
    Lock::parse(&committed).expect("fixture lock parses");
    assert_eq!(
        resolved.rendered, committed,
        "palm/tests/fixtures/compose/clusters/fixture/cluster.lock is not the lock resolve \
         authors — BLESS=1 re-authors it after an intentional change"
    );
}
