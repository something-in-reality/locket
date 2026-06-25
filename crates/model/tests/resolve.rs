//! The one reader against a real tree: arrange a minimal data repo on
//! disk, resolve it, assert the lock that comes out.

use std::fs;
use std::path::Path;

use model::Module;
use model::resolve;

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("creating fixture dirs");
    }
    fs::write(path, body).expect("writing fixture file");
}

/// The host's hardware report. palm reads only `system` from it now —
/// disk layout is the host's own `disko.nix`, which the lock does not model.
const FACTER: &str = r#"{ "system": "aarch64-linux" }"#;

fn fixture(root: &Path) {
    write(
        root,
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        baseline = ["nix", "runtime", "identity-ssh"]

        [hosts.a]
        features = ["dev", "users/dyl"]
        "#,
    );
    // Baseline features carry configuration — they classify as imports.
    for implied in ["nix", "runtime", "identity-ssh"] {
        write(
            root,
            &format!("features/{implied}/default.nix"),
            "{ nixos = { }; }\n",
        );
    }
    // A bare module: an empty file installs pkgs.helix and nothing else.
    write(root, "features/dev/helix.nix", "");
    // A grouped feature: dev places this dotfile under a `git/` subdir for
    // every human account — the home tree sits below the feature root, as in
    // the real data repo (features/dev/git/home/...).
    write(root, "features/dev/git/home/.gitconfig", "[user]\n");
    // A root secret on a baseline feature, grouped under `nix/`: skipped here
    // (deploy-time delivery), never placed into the lock.
    write(root, "features/nix/root/run/secrets/token.secret", "tok\n");
    // A root config file: placed at the absolute path from /, root-owned.
    write(root, "features/nix/root/etc/foo.conf", "x\n");
    write(root, "features/users/dyl/default.nix", "{ user = { }; }\n");
    write(root, "features/users/dyl/home/.config/git/identity", "[]\n");
    write(
        root,
        "features/users/dyl/home/.config/git/token.secret",
        "t\n",
    );
    write(root, "hosts/a/facter.json", FACTER);
    write(root, "hosts/a/id.pub", "0a0a\n");
}

#[test]
fn resolve_projects_a_minimal_cluster() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());

    // act
    let resolved = resolve::resolve(None, Some(repo.path())).expect("resolve");

    // assert — the projection is complete and in declared order
    let host = &resolved.lock.hosts["a"];
    assert_eq!(host.system.as_deref(), Some("aarch64-linux"));
    assert_eq!(
        host.features,
        ["nix", "runtime", "identity-ssh", "dev", "users/dyl"]
    );

    // Modules are classified: baseline features are imports, the empty
    // helix.nix is a package, the account module is not enumerated here.
    assert_eq!(
        host.modules,
        [
            Module::Import {
                path: "features/nix/default.nix".into()
            },
            Module::Import {
                path: "features/runtime/default.nix".into()
            },
            Module::Import {
                path: "features/identity-ssh/default.nix".into()
            },
            Module::Package {
                name: "helix".into()
            },
        ]
    );

    // Home files resolve to absolute, user-owned destinations: the user's own
    // dotfile, and the grouped dev dotfile placed for that human.
    // Two home files (user-owned) and one root file (root-owned); the two
    // `.secret` files carry no lock entry — a secret is a deploy-time delivery.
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
    // The grouped dev dotfile: tree found below `git/`, placed at the home root.
    let gitconfig = host
        .files
        .iter()
        .find(|p| p.dst == "/home/dyl/.gitconfig")
        .expect("grouped dev home file");
    assert_eq!(gitconfig.owner, "dyl");
    assert_eq!(gitconfig.src, "features/dev/git/home/.gitconfig");

    // The root config file: absolute path from /, root-owned; the pre-existing
    // top-level dir (/etc) is not created.
    let foo = host
        .files
        .iter()
        .find(|p| p.dst == "/etc/foo.conf")
        .expect("root file");
    assert_eq!(foo.owner, "root");
    assert_eq!(foo.group, "root");
    assert_eq!(foo.src, "features/nix/root/etc/foo.conf");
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
        "[hosts.a]\nfeatures = [\"ghost\"]\n",
    );

    // act
    let err = resolve::resolve(None, Some(repo.path()))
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
        "[cluster]\nbaseline = []\n[hosts.a]\nfeatures = [\"dev\", \"dev\"]\n",
    );

    // act
    let err = resolve::resolve(None, Some(repo.path()))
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
        "[cluster]\nbaseline = [\"nix\"]\n[hosts.a]\nfeatures = [\"nix\"]\n",
    );

    // act
    let err = resolve::resolve(None, Some(repo.path()))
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
        "[cluster]\nbaseline = [\"ghost\"]\n[hosts.a]\nfeatures = [\"users/dyl\"]\n",
    );

    // act
    let err = resolve::resolve(None, Some(repo.path()))
        .err()
        .expect("resolve should refuse");

    // assert
    assert!(err.to_string().contains("ghost"), "{err:#}");
}
