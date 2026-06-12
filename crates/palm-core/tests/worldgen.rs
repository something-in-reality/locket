//! The one reader against a real tree: arrange a minimal data repo on
//! disk, plan it, assert the world that comes out.

use std::fs;
use std::path::Path;

use palm_core::model::Firmware;
use palm_core::worldgen;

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
        [hosts.a]
        features = ["users/dyl"]
        components = ["hello"]
        "#,
    );
    for implied in ["base", "runtime", "identity-ssh"] {
        write(root, &format!("features/{implied}/default.nix"), "{ }\n");
    }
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
        ["base", "runtime", "users/dyl", "identity-ssh"]
    );

    let boot = host.boot.as_ref().expect("boot derived without a profile");
    assert_eq!(boot.device, "/dev/vda");
    assert_eq!(boot.firmware, Firmware::Efi);
    assert_eq!(boot.modules, ["virtio_pci", "virtio_blk"]);

    let homes = &host.homes["dyl"];
    assert_eq!(homes.len(), 1);
    assert_eq!(homes[0].dst, ".config/git/identity");

    let sealed = &host.sealed["dyl"];
    assert_eq!(sealed.len(), 1);
    assert_eq!(
        sealed[0].src,
        "hosts/a/sealed/features/users/dyl/home/.config/git/token.secret.age"
    );
    assert_eq!(sealed[0].dst, ".config/git/token");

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
