//! The one reader against a real tree: arrange a minimal data repo on
//! disk, plan it, assert the world that comes out.

use std::fs;
use std::path::Path;

use world::model::{Firmware, Leaf};
use world::worldgen;

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("creating fixture dirs");
    }
    fs::write(path, body).expect("writing fixture file");
}

/// A report the boot rule reads: one EFI machine, one real disk, one
/// config drive to ignore.
const FACTER: &str = r#"{
  "system": "aarch64-linux",
  "uefi": { "supported": true },
  "hardware": { "disk": [
    { "sysfs_id": "/class/block/vdb",
      "drivers": ["virtio-pci"],
      "resources": [{ "type": "size", "unit": "sectors", "value_1": 964, "value_2": 512 }] },
    { "sysfs_id": "/class/block/vda",
      "drivers": ["virtio-pci", "virtio_blk"],
      "resources": [{ "type": "size", "unit": "sectors", "value_1": 134217728, "value_2": 512 }] }
  ] }
}"#;

fn fixture(root: &Path) {
    write(
        root,
        "clusters/dev.toml",
        r#"
        [cluster]
        baseline = ["base", "runtime", "identity-ssh"]

        [hosts.a]
        features = ["dev", "users/dyl"]
        components = ["hello"]
        "#,
    );
    // Baseline features carry configuration — they classify as modules.
    for implied in ["base", "runtime", "identity-ssh"] {
        write(
            root,
            &format!("features/{implied}/default.nix"),
            "{ nixos = { }; }\n",
        );
    }
    // A bare leaf: an empty file installs pkgs.helix and nothing else.
    write(root, "features/dev/helix.nix", "");
    // A grouped feature: dev places this dotfile under a `git/` subdir for
    // every human account — the home tree sits below the feature root, as in
    // the real data repo (features/dev/git/home/...).
    write(root, "features/dev/git/home/.gitconfig", "[user]\n");
    // A system secret on a baseline feature, grouped under `nix/`, lands at an
    // absolute path mirroring its position under system/.
    write(
        root,
        "features/base/nix/system/run/secrets/token.secret",
        "tok\n",
    );
    write(root, "features/users/dyl/default.nix", "{ user = { }; }\n");
    write(root, "features/users/dyl/home/.config/git/identity", "[]\n");
    write(
        root,
        "features/users/dyl/home/.config/git/token.secret",
        "t\n",
    );
    write(root, "components/hello.wasm", "\0asm");
    write(root, "hosts/a/facter.json", FACTER);
    write(root, "hosts/a/id.pub", "0a0a\n");
}

#[test]
fn plan_projects_a_minimal_cluster() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());

    // act
    let generated = worldgen::plan(None, Some(repo.path())).expect("plan");

    // assert — the projection is complete and in declared order
    let host = &generated.world.hosts["a"];
    assert_eq!(host.system.as_deref(), Some("aarch64-linux"));
    assert_eq!(
        host.features,
        ["base", "runtime", "identity-ssh", "dev", "users/dyl"]
    );

    // Leaves are classified: baseline features are modules, the empty
    // helix.nix is a package, the account leaf is not enumerated here.
    assert_eq!(
        host.leaves,
        [
            Leaf::Module {
                path: "features/base/default.nix".into()
            },
            Leaf::Module {
                path: "features/runtime/default.nix".into()
            },
            Leaf::Module {
                path: "features/identity-ssh/default.nix".into()
            },
            Leaf::Package {
                name: "helix".into()
            },
        ]
    );

    let boot = host.boot.as_ref().expect("boot derived without a profile");
    assert_eq!(boot.device, "/dev/vda");
    assert_eq!(boot.firmware, Firmware::Efi);
    assert_eq!(boot.modules, ["virtio_pci", "virtio_blk"]);

    // Home files resolve to absolute, user-owned destinations: the user's own
    // dotfile, and the grouped dev dotfile placed for that human.
    assert_eq!(host.homes.len(), 2);
    let identity = host
        .homes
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
        .homes
        .iter()
        .find(|p| p.dst == "/home/dyl/.gitconfig")
        .expect("grouped dev home file");
    assert_eq!(gitconfig.owner, "dyl");
    assert_eq!(gitconfig.src, "features/dev/git/home/.gitconfig");

    // One sealed list for both: a home secret (user-owned, under the home)
    // and a system secret (root-owned, at an absolute path).
    assert_eq!(host.sealed.len(), 2);
    let git = host
        .sealed
        .iter()
        .find(|p| p.dst == "/home/dyl/.config/git/token")
        .expect("home secret");
    assert_eq!(
        git.src,
        "hosts/a/sealed/features/users/dyl/home/.config/git/token.secret.age"
    );
    assert_eq!(git.owner, "dyl");
    let tok = host
        .sealed
        .iter()
        .find(|p| p.dst == "/run/secrets/token")
        .expect("system secret");
    assert_eq!(
        tok.src,
        "hosts/a/sealed/features/base/nix/system/run/secrets/token.secret.age"
    );
    assert_eq!(tok.owner, "root");
    assert_eq!(tok.group, "root");
    assert_eq!(tok.dirs, ["/run/secrets"]);

    assert_eq!(host.components.len(), 1);
    assert_eq!(host.components[0].path, "components/hello.wasm");
}

#[test]
fn plan_refuses_a_feature_that_does_not_exist() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev.toml",
        "[hosts.a]\nfeatures = [\"ghost\"]\n",
    );

    // act
    let err = worldgen::plan(None, Some(repo.path()))
        .err()
        .expect("plan should refuse");

    // assert
    assert!(err.to_string().contains("ghost"), "{err:#}");
}

#[test]
fn plan_refuses_a_duplicate_feature() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev.toml",
        "[cluster]\nbaseline = []\n[hosts.a]\nfeatures = [\"dev\", \"dev\"]\n",
    );

    // act
    let err = worldgen::plan(None, Some(repo.path()))
        .err()
        .expect("plan should refuse");

    // assert
    assert!(err.to_string().contains("twice"), "{err:#}");
}

#[test]
fn plan_refuses_a_host_redeclaring_a_baseline_feature() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev.toml",
        "[cluster]\nbaseline = [\"base\"]\n[hosts.a]\nfeatures = [\"base\"]\n",
    );

    // act
    let err = worldgen::plan(None, Some(repo.path()))
        .err()
        .expect("plan should refuse");

    // assert
    assert!(err.to_string().contains("baseline"), "{err:#}");
}

#[test]
fn plan_refuses_a_baseline_feature_that_does_not_exist() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev.toml",
        "[cluster]\nbaseline = [\"ghost\"]\n[hosts.a]\nfeatures = [\"users/dyl\"]\n",
    );

    // act
    let err = worldgen::plan(None, Some(repo.path()))
        .err()
        .expect("plan should refuse");

    // assert
    assert!(err.to_string().contains("ghost"), "{err:#}");
}

#[test]
fn plan_refuses_a_component_without_an_artifact() {
    // arrange
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    fs::remove_file(repo.path().join("components/hello.wasm")).expect("rm");

    // act
    let err = worldgen::plan(None, Some(repo.path()))
        .err()
        .expect("plan should refuse");

    // assert
    assert!(err.to_string().contains("hello"), "{err:#}");
}
