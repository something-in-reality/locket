//! The one reader against a real tree: arrange a minimal data repo on
//! disk, resolve it, assert the lock that comes out.

use std::fs;
use std::path::Path;

use palm::Seed;
use palm::{FeaturePath, lock::resolve};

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
        features = ["nix", "nixos", "network"]
        log = "a"

        [hosts.a]
        system = "aarch64-linux"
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
    // A .secret on a cluster feature: skipped at resolve, delivered at deploy.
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
    assert_eq!(resolved.lock.log.as_ref().map(|h| h.as_str()), Some("a"));
    // No database named — the lock carries none.
    assert_eq!(resolved.lock.database, None);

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
fn a_cloud_member_locks_its_cloud_fact_and_no_persist() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        features = ["nix"]
        log = "worker"

        [cluster.cloud]
        image = "https://example.com/member-v1.qcow2.gz"

        [hosts.worker]
        system = "x86_64-linux"
        features = ["users/dyl"]

        [hosts.worker.cloud]
        size = "s-1vcpu-2gb"
        region = "syd1"
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    let host = &resolved.lock.hosts["worker"];
    let cloud = host.cloud.as_ref().expect("the cloud fact rides the lock");
    assert_eq!(cloud.size, "s-1vcpu-2gb");
    assert_eq!(cloud.region, "syd1");
    // A stateful disk persists everything: no persist fact exists, not even
    // the log service's state or the secret destinations metal would derive.
    assert!(host.persist.is_empty());
    // The rendered lock carries the fact for compose to read.
    assert!(resolved.lock.to_json().unwrap().contains("\"cloud\""));
}

#[test]
fn builder_table_threads_jobs_and_cores_into_the_lock() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        features = ["nix"]

        [cluster.builder]
        host = "a"
        jobs = 8
        cores = 4

        [hosts.a]
        system = "aarch64-linux"
        features = ["users/dyl"]
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    let builder = resolved.lock.builder.as_ref().expect("builder");
    assert_eq!(builder.host.as_str(), "a");
    assert_eq!(resolved.lock.jobs(), 8);
    assert_eq!(resolved.lock.cores(), 4);
}

#[test]
fn builder_string_defaults_jobs_to_two_and_cores_to_zero() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        features = ["nix"]
        builder = "a"

        [hosts.a]
        system = "aarch64-linux"
        features = ["users/dyl"]
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    assert_eq!(resolved.lock.jobs(), 2);
    assert_eq!(resolved.lock.cores(), 0);
}

#[test]
fn a_lock_that_predates_the_builder_table_still_parses() {
    let lock: palm::Lock = serde_json::from_str(
        r#"{
            "cluster": "dev",
            "builder": "a",
            "builder_jobs": 8,
            "relay": null,
            "hosts": {}
        }"#,
    )
    .expect("parse");
    let builder = lock.builder.as_ref().expect("builder");
    assert_eq!(builder.host.as_str(), "a");
    // The flat knob fields left the schema: the old rev rebuilds with the
    // defaults, and the next push re-authors the table form.
    assert_eq!(lock.jobs(), 2);
    assert_eq!(lock.cores(), 0);
}

#[test]
fn database_lands_the_host_and_its_persist() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        features = ["nix"]

        [cluster.app-services]
        database = "a"

        [hosts.a]
        system = "aarch64-linux"
        features = ["users/dyl"]
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    assert_eq!(
        resolved.lock.database.as_ref().map(|h| h.as_str()),
        Some("a")
    );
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
fn object_list_form_defaults_grace() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        features = ["nix"]

        [cluster.app-services]
        object = ["a"]

        [hosts.a]
        system = "aarch64-linux"
        features = ["users/dyl"]
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    assert_eq!(
        resolved
            .lock
            .object_hosts
            .iter()
            .map(|h| h.as_str())
            .collect::<Vec<_>>(),
        ["a"]
    );
    assert_eq!(resolved.lock.object_grace_days, Some(7));
}

#[test]
fn object_table_form_carries_grace() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        features = ["nix"]

        [cluster.app-services.object]
        hosts = ["a"]
        grace_days = 30

        [hosts.a]
        system = "aarch64-linux"
        features = ["users/dyl"]
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    assert_eq!(
        resolved
            .lock
            .object_hosts
            .iter()
            .map(|h| h.as_str())
            .collect::<Vec<_>>(),
        ["a"]
    );
    assert_eq!(resolved.lock.object_grace_days, Some(30));
}

#[test]
fn data_absent_carries_neither_database_nor_object() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    assert_eq!(resolved.lock.database, None);
    assert!(resolved.lock.object_hosts.is_empty());
    assert_eq!(resolved.lock.object_grace_days, None);
}

#[test]
fn app_on_a_declared_host_locks() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        features = ["nix"]

        [hosts.a]
        system = "aarch64-linux"
        features = ["users/dyl"]

        [apps.collector]
        source = "github:012-dev/collector"
        hosts = ["a"]
        "#,
    );

    let resolved = resolve::resolve(&seed(), &repo.path().join("clusters/dev")).expect("resolve");
    let app = &resolved.lock.apps["collector"];
    assert_eq!(app.source, "github:012-dev/collector");
    assert_eq!(
        app.hosts.iter().map(|h| h.as_str()).collect::<Vec<_>>(),
        ["a"]
    );
}

#[test]
fn app_naming_an_undeclared_host_refuses() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        features = ["nix"]

        [hosts.a]
        system = "aarch64-linux"
        features = ["users/dyl"]

        [apps.collector]
        source = "github:012-dev/collector"
        hosts = ["ghost"]
        "#,
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(err.to_string().contains("ghost"), "{err:#}");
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
fn app_with_a_spaced_source_refuses() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        r#"
        [cluster]
        features = ["nix"]

        [hosts.a]
        system = "aarch64-linux"
        features = ["users/dyl"]

        [apps.collector]
        source = "github:012-dev/collector extra"
        hosts = ["a"]
        "#,
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(err.to_string().contains("spaces"), "{err:#}");
}

#[test]
fn resolve_refuses_a_feature_that_does_not_exist() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[hosts.a]\nsystem = \"x86_64-linux\"\nfeatures = [\"ghost\"]\n",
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
        "[cluster]\nfeatures = []\n[hosts.a]\nsystem = \"x86_64-linux\"\nfeatures = [\"dev\", \"dev\"]\n",
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(err.to_string().contains("twice"), "{err:#}");
}

#[test]
fn resolve_refuses_a_host_redeclaring_a_cluster_feature() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[cluster]\nfeatures = [\"nix\"]\n[hosts.a]\nsystem = \"x86_64-linux\"\nfeatures = [\"nix\"]\n",
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(err.to_string().contains("cluster features"), "{err:#}");
}

#[test]
fn resolve_refuses_a_cluster_feature_that_does_not_exist() {
    let repo = tempfile::tempdir().expect("tempdir");
    fixture(repo.path());
    write(
        repo.path(),
        "clusters/dev/cluster.toml",
        "[cluster]\nfeatures = [\"ghost\"]\n[hosts.a]\nsystem = \"x86_64-linux\"\nfeatures = [\"users/dyl\"]\n",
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
        "[cluster]\nlog = \"ghost\"\n[hosts.a]\nsystem = \"x86_64-linux\"\nfeatures = [\"users/dyl\"]\n",
    );

    let err = resolve::resolve(&seed(), &repo.path().join("clusters/dev"))
        .err()
        .expect("resolve should refuse");

    assert!(err.to_string().contains("ghost"), "{err:#}");
}
