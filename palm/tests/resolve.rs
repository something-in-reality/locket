//! The one reader against a real tree: arrange a minimal data repo on
//! disk, resolve it, assert the lock that comes out.

use std::fs;
use std::path::Path;

use palm::Seed;
use palm::{FeaturePath, lock::manifest::Provider, lock::resolve};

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
        [nixos]
        features = ["nix", "nixos", "network"]

        [cluster.services]
        log = { hosts = ["a"] }

        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        features = ["dev", "users/dyl"]
        "#,
    );
    // Cluster features — each becomes a module subpath in the lock.
    for implied in ["nix", "nixos", "network"] {
        write(
            root,
            &format!("features/{implied}/default.nix"),
            "{ nixos = { }; }\n",
        );
    }
    write(root, "features/dev/helix.nix", "");
    // Grouped feature: home tree sits below a feature subdir (features/dev/git/home/…).
    write(root, "features/dev/git/home/.gitconfig", "[user]\n");
    // A .secret on a cluster feature: skipped at resolve, delivered at push.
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
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");

    // The cluster-total marker rides the lock; compose reads it there.
    assert_eq!(resolved.lock.log_host().map(|h| h.as_str()), Some("a"));
    // No database named — the lock carries none.
    assert!(resolved.lock.database.is_none());

    let host = &resolved.lock.hosts["a"];
    // arch is declared, not read.
    assert_eq!(host.system.as_str(), "aarch64-linux");
    assert_eq!(
        host.features
            .iter()
            .map(FeaturePath::as_str)
            .collect::<Vec<_>>(),
        ["nix", "nixos", "network", "dev", "users/dyl"]
    );

    // 4 modules: three cluster default.nix plus dev/helix.nix.
    assert_eq!(host.modules.len(), 4);

    // 3 files: 2 home (user .config + grouped dev .gitconfig), 1 root;
    // .secret files excluded — delivered at push and enroll, not lock entries.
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
fn a_cloud_member_locks_the_machine_it_is_made_from() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [nixos]
        features = ["nix"]

        [cluster.services]
        log = { hosts = ["worker"] }

        [cluster.cloud]
        image = "https://example.com/member-v1.qcow2.gz"

        [nixos.hosts.worker]
        placement = { cloud = "digital-ocean", size = "s-1vcpu-2gb", region = "syd1" }
        architecture = "x86_64"
        features = ["users/dyl"]
        persist = ["/home/dyl"]
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    let host = &resolved.lock.hosts["worker"];
    // The double is derived; the manifest declared the architecture alone.
    assert_eq!(host.system.as_str(), "x86_64-linux");
    let cloud = host
        .placement
        .cloud()
        .expect("the machine to make rides the lock");
    assert_eq!(cloud.provider, Provider::DigitalOcean);
    assert_eq!(cloud.size, "s-1vcpu-2gb");
    assert_eq!(cloud.region, "syd1");
    // Persist is a NixOS fact, not a metal one: the declaration is resolved
    // wherever a closure is composed.
    assert!(host.persist.iter().any(|p| p.path == "/home/dyl"));
    // compose reads the machine story off the placement.
    let json = resolved.lock.to_json().unwrap();
    assert!(json.contains("\"placement\""));
    assert!(json.contains("\"cloud\": \"digital-ocean\""), "{json}");
}

#[test]
fn builder_table_threads_jobs_and_cores_into_the_lock() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [nixos]
        features = ["nix"]

        [cluster.services]
        builder = { hosts = ["a"], jobs = 8, cores = 4 }

        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        features = ["users/dyl"]
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    let builder = resolved.lock.builder.as_ref().expect("builder");
    assert_eq!(builder.hosts[0].as_str(), "a");
    assert_eq!(resolved.lock.jobs(), 8);
    assert_eq!(resolved.lock.cores(), 4);
}

#[test]
fn database_lands_the_host_and_its_persist() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [nixos]
        features = ["nix"]

        [cluster.app-services]
        database = { hosts = ["a"] }

        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        features = ["users/dyl"]
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    assert_eq!(resolved.lock.database_host().map(|h| h.as_str()), Some("a"));
    // postgres state persists, derived from the fact — not under
    // /var/lib/private, since postgres is not DynamicUser.
    let host = &resolved.lock.hosts["a"];
    assert!(
        host.persist.iter().any(|p| p.path == "/var/lib/postgresql"),
        "{:?}",
        host.persist
    );
}

#[test]
fn object_defaults_grace() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [nixos]
        features = ["nix"]

        [cluster.services]
        object = { hosts = ["a"] }

        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        features = ["users/dyl"]
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    let object = resolved.lock.object.as_ref().expect("object");
    assert_eq!(object.hosts[0].as_str(), "a");
    assert_eq!(object.grace_days, 7);
}

#[test]
fn object_carries_grace() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [nixos]
        features = ["nix"]

        [cluster.services]
        object = { hosts = ["a"], grace-days = 30 }

        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        features = ["users/dyl"]
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    let object = resolved.lock.object.as_ref().expect("object");
    assert_eq!(object.hosts[0].as_str(), "a");
    assert_eq!(object.grace_days, 30);
}

#[test]
fn data_absent_carries_neither_database_nor_object() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    assert!(resolved.lock.database.is_none());
    assert!(resolved.lock.object.is_none());
}

#[test]
fn apps_refuse_at_resolve() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [nixos]
        features = ["nix"]

        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        features = ["users/dyl"]

        [apps.collector]
        source = "github:012-dev/collector"
        hosts = ["a"]
        "#,
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(err.to_string().contains("apps: not implemented"), "{err:#}");
}

#[test]
fn runtime_hosts_refuse_at_resolve() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [nixos]
        features = ["nix"]

        [nixos.hosts.a]
        placement = "metal"
        architecture = "aarch64"
        features = ["users/dyl"]

        [runtime.hosts.sensor]
        architecture = "aarch64"
        "#,
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(
        err.to_string().contains("runtime hosts: not implemented"),
        "{err:#}"
    );
}

#[test]
fn no_apps_is_absent_from_the_lock() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    assert!(resolved.lock.apps.is_empty());
    // skip_serializing_if empty: no `apps` key in the rendered lock.
    let rendered = resolved.lock.to_json().unwrap();
    assert!(!rendered.contains("\"apps\""), "{rendered}");
}

#[test]
fn resolve_refuses_a_feature_that_does_not_exist() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[nixos.hosts.a]\nplacement = \"metal\"\narchitecture = \"x86_64\"\nfeatures = [\"ghost\"]\n",
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(err.to_string().contains("ghost"), "{err:#}");
}

#[test]
fn resolve_refuses_a_duplicate_feature() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[nixos]\nfeatures = []\n[nixos.hosts.a]\nplacement = \"metal\"\narchitecture = \"x86_64\"\nfeatures = [\"dev\", \"dev\"]\n",
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(err.to_string().contains("twice"), "{err:#}");
}

#[test]
fn resolve_refuses_a_host_redeclaring_a_nixos_feature() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[nixos]\nfeatures = [\"nix\"]\n[nixos.hosts.a]\nplacement = \"metal\"\narchitecture = \"x86_64\"\nfeatures = [\"nix\"]\n",
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(err.to_string().contains("nixos features"), "{err:#}");
}

#[test]
fn resolve_refuses_a_nixos_feature_that_does_not_exist() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[nixos]\nfeatures = [\"ghost\"]\n[nixos.hosts.a]\nplacement = \"metal\"\narchitecture = \"x86_64\"\nfeatures = [\"users/dyl\"]\n",
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(err.to_string().contains("ghost"), "{err:#}");
}

#[test]
fn resolve_refuses_a_log_host_the_cluster_does_not_declare() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[cluster.services]\nlog = { hosts = [\"ghost\"] }\n[nixos.hosts.a]\nplacement = \"metal\"\narchitecture = \"x86_64\"\nfeatures = [\"users/dyl\"]\n",
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(err.to_string().contains("ghost"), "{err:#}");
}
