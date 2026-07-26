//! Seedless validation against a real tree: arrange a data repo with a
//! committed lock, check it, and assert a drifted host set is caught.

use std::fs;
use std::path::Path;

use palm::lock::resolve;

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
        [nixos]
        features = ["nix"]

        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        features = ["users/dyl"]
        "#,
    );
    write(root, "features/nix/default.nix", "{ nixos = { }; }\n");
    write(root, "features/users/dyl/default.nix", "{ user = { }; }\n");
}

fn write_lock(root: &Path, hosts: &str) {
    write(
        root,
        "clusters/dev/cluster.lock",
        &format!("{{ \"cluster\": \"dev\", \"hosts\": {hosts} }}\n"),
    );
}

#[test]
fn check_accepts_a_matching_lock() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write_lock(repo.path(), r#"{ "a": {} }"#);

    resolve::check(&repo.path().join("clusters/dev")).expect("check");
}

#[test]
fn check_refuses_a_drifted_lock_host_set() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write_lock(repo.path(), r#"{ "b": {} }"#);

    let err = resolve::check(&repo.path().join("clusters/dev")).expect_err("check should refuse");

    assert!(err.to_string().contains("host set"), "{err:#}");
}
