//! Seedless validation against a real tree. `check` re-derives the tree pin
//! with `nix hash path`, so these tests run where nix runs — which is
//! everywhere the workspace builds.

use std::fs;
use std::path::Path;

use protocol::lock::NixpkgsPin;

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
        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        users = ["dyl"]
        "#,
    );
    write(root, "users/dyl/default.nix", "{ }\n");
}

/// The same cluster with one cloud host, whose placement is written in the
/// provider's own fields — `placement` is what varies between the two
/// spellings below.
fn cloud(placement: &str) -> String {
    format!(
        r#"
        [cluster]
        nixpkgs = "nixos-unstable"
        repo = "https://github.com/012-dev/fixture.git"
        [nixos.hosts.a]
        placement = {placement}
        architecture = "x86_64"
        users = ["dyl"]
        "#
    )
}

/// Author the lock the way apply does: resolve under the re-derived tree
/// pin, write it out.
fn author(root: &Path) {
    let nixpkgs = NixpkgsPin::github(
        "nixos-unstable".into(),
        "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".into(),
        "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=".into(),
    );
    let resolved = palm::resolve::resolve(
        &root.join("clusters/dev"),
        palm::resolve::Pins {
            nixpkgs,
            tree: builder::store::pin_tree(root).expect("pin"),
            images: Default::default(),
        },
    )
    .expect("resolve");
    resolved.commit().expect("write the lock");
}

#[test]
fn check_accepts_the_lock_apply_authors() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    author(repo.path());

    palm::check::check(&repo.path().join("clusters/dev")).expect("check");
}

#[test]
fn check_refuses_a_drifted_tree() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    author(repo.path());
    // The tree moves after authoring; the committed pin no longer matches.
    write(repo.path(), "users/dyl/home/.zshrc", "z\n");

    let err = palm::check::check(&repo.path().join("clusters/dev")).expect_err("check refuses");
    assert!(
        format!("{err:#}").contains("run palm apply to re-author it"),
        "{err:#}"
    );
}

#[test]
fn check_refuses_a_drifted_declaration() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    author(repo.path());
    let manifest = repo.path().join("clusters/dev/cluster.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("aarch64", "x86_64")).unwrap();

    let err = palm::check::check(&repo.path().join("clusters/dev")).expect_err("check refuses");
    assert!(
        format!("{err:#}").contains("run palm apply to re-author it"),
        "{err:#}"
    );
}

#[test]
fn check_holds_the_pin_to_the_declared_branch() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    author(repo.path());
    let manifest = repo.path().join("clusters/dev/cluster.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("nixos-unstable", "nixos-25.11")).unwrap();

    let err = palm::check::check(&repo.path().join("clusters/dev")).expect_err("check refuses");
    let err = format!("{err:#}");
    assert!(err.contains("nixos-25.11"), "{err}");
    assert!(err.contains("re-resolve"), "{err}");
}

/// A cloud placement is read by the provider whose fields it is written in,
/// and that reading is the one an apply plans a machine from — so a key
/// spelled wrong is refused where CI runs rather than at the apply that
/// creates the instance.
#[test]
fn check_refuses_a_placement_an_apply_could_not_plan() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    let placed = r#"{ cloud = "gcp", machine-type = "e2-small", zone = "us-central1-a" }"#;
    write(repo.path(), "clusters/dev/cluster.toml", &cloud(placed));
    author(repo.path());
    palm::check::check(&repo.path().join("clusters/dev")).expect("a placed cloud host");

    for (typo, named) in [
        (
            r#"{ cloud = "gcp", machine-typ = "e2-small", zone = "us-central1-a" }"#,
            "a gcp placement declares `machine-type`",
        ),
        (
            r#"{ cloud = "gcp", machine-type = "e2-small", zone = "us-central1" }"#,
            "is not a zone",
        ),
    ] {
        write(repo.path(), "clusters/dev/cluster.toml", &cloud(typo));
        let err = palm::check::check(&repo.path().join("clusters/dev")).expect_err("refuses");
        let err = format!("{err:#}");
        assert!(err.contains(named), "{err}");
        assert!(err.contains("host `a`"), "{err}");
    }
}

#[test]
fn check_names_a_missing_lock() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());

    let err = palm::check::check(&repo.path().join("clusters/dev")).expect_err("check refuses");
    assert!(
        format!("{err:#}").contains("run palm apply to author it"),
        "{err:#}"
    );
}
