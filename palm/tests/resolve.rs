//! The one reader against a real tree: arrange a minimal data repo on
//! disk, resolve it, assert the lock that comes out.

use std::fs;
use std::path::Path;

use palm::identity::Seed;
use palm::{FeaturePath, Platform, resolve};

/// A fixture seed; resolve derives each host's endpoint id from it.
fn seed() -> Seed {
    Seed::test_only([3u8; 32])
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
        baseline = ["nix", "runtime", "network"]

        [hosts.a]
        system = "aarch64-linux"
        features = ["dev", "users/dyl"]
        "#,
    );
    // Baseline features — each becomes a module subpath in the lock.
    for implied in ["nix", "runtime", "network"] {
        write(
            root,
            &format!("features/{implied}/default.nix"),
            "{ nixos = { }; }\n",
        );
    }
    write(root, "features/dev/helix.nix", "");
    // Grouped feature: home tree sits below a feature subdir (features/dev/git/home/…).
    write(root, "features/dev/git/home/.gitconfig", "[user]\n");
    // A .secret on a baseline feature: skipped at resolve, delivered at deploy.
    write(root, "features/nix/root/run/secrets/token.secret", "tok\n");
    write(root, "features/nix/root/etc/foo.conf", "x\n");
    write(root, "features/users/dyl/default.nix", "{ user = { }; }\n");
    write(root, "features/users/dyl/home/.config/git/identity", "[]\n");
    write(
        root,
        "features/users/dyl/home/.config/git/token.secret",
        "t\n",
    );
}

#[test]
fn resolve_projects_a_minimal_cluster() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());

    // act
    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");

    // assert
    let host = &resolved.lock.hosts["a"];
    // arch is declared, not read; no cloud ⇒ metal.
    assert_eq!(host.system.as_str(), "aarch64-linux");
    assert_eq!(host.platform, Platform::Metal);
    assert_eq!(
        host.features
            .iter()
            .map(FeaturePath::as_str)
            .collect::<Vec<_>>(),
        ["nix", "runtime", "network", "dev", "users/dyl"]
    );

    // 4 modules: three baseline default.nix plus dev/helix.nix.
    assert_eq!(host.modules.len(), 4);

    // 3 files: 2 home (user .config + grouped dev .gitconfig), 1 root;
    // .secret files excluded — deploy-time delivery, not lock entries.
    assert_eq!(host.files.len(), 3);
    let identity = host
        .files
        .iter()
        .find(|p| p.dst == "/home/dyl/.config/git/identity")
        .expect("identity home file");
    assert_eq!(identity.owner, "dyl");
    assert_eq!(identity.group, "users");
    assert_eq!(
        identity.dirs,
        ["/home/dyl/.config", "/home/dyl/.config/git"]
    );
    let gitconfig = host
        .files
        .iter()
        .find(|p| p.dst == "/home/dyl/.gitconfig")
        .expect("grouped dev home file");
    assert_eq!(gitconfig.owner, "dyl");

    // /etc pre-exists — dirs is empty.
    let foo = host
        .files
        .iter()
        .find(|p| p.dst == "/etc/foo.conf")
        .expect("root file");
    assert_eq!(foo.owner, "root");
    assert_eq!(foo.group, "root");
    assert!(foo.dirs.is_empty());
}

#[test]
fn resolve_refuses_a_feature_that_does_not_exist() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[hosts.a]\nsystem = \"x86_64-linux\"\nfeatures = [\"ghost\"]\n",
    );

    // act
    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    // assert
    assert!(err.to_string().contains("ghost"), "{err:#}");
}

#[test]
fn resolve_refuses_a_duplicate_feature() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[cluster]\nbaseline = []\n[hosts.a]\nsystem = \"x86_64-linux\"\nfeatures = [\"dev\", \"dev\"]\n",
    );

    // act
    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    // assert
    assert!(err.to_string().contains("twice"), "{err:#}");
}

#[test]
fn resolve_refuses_a_host_redeclaring_a_baseline_feature() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[cluster]\nbaseline = [\"nix\"]\n[hosts.a]\nsystem = \"x86_64-linux\"\nfeatures = [\"nix\"]\n",
    );

    // act
    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    // assert
    assert!(err.to_string().contains("baseline"), "{err:#}");
}

#[test]
fn resolve_refuses_a_baseline_feature_that_does_not_exist() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[cluster]\nbaseline = [\"ghost\"]\n[hosts.a]\nsystem = \"x86_64-linux\"\nfeatures = [\"users/dyl\"]\n",
    );

    // act
    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    // assert
    assert!(err.to_string().contains("ghost"), "{err:#}");
}
