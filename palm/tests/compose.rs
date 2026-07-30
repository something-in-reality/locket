//! The lock palm writes is a lock compose can read: the committed fixture
//! is the lock `resolve.rs` asserts resolve authors, carried through the
//! one interpreter to every host's toplevel — both architectures, so both
//! are reached. Evaluation only: the projection forces `drvPath`, which
//! instantiates and never builds. It is the one gate whose absence is
//! discovered after `palm apply` has made a rev truth.
//!
//! One `nix eval --json` of `tests/compose/projection.nix` feeds every
//! test here. Evaluation is expensive, so the projection is memoised to
//! `target/` under a digest of everything it reads — the workspace's nix
//! tree, the fixture, protocol's documents — and nextest's process-per-test
//! model is met with a file lock: the first test evaluates, the rest read.
//! `BLESS=1` through `resolve.rs` re-authors an edited fixture.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde::Deserialize;
use sha2::Digest;

#[derive(Deserialize)]
struct Projection {
    topology: Topology,
    trusted: Vec<String>,
    hosts: BTreeMap<String, Host>,
    log: Log,
    object: Object,
    builder: Builder,
    tenant_stamped: Drv,
    relocated: Relocated,
}

#[derive(Deserialize)]
struct Topology {
    log: Vec<String>,
}

#[derive(Deserialize)]
struct Host {
    system: String,
    drv: Drv,
    units: Vec<String>,
    daemon: Daemon,
    opener: Opener,
    topology_log: Vec<String>,
    trusted_keys: Vec<String>,
    udp_ports: Vec<u16>,
    substituters: Vec<String>,
    secret_root_rules: Vec<String>,
    secret_targets: Vec<String>,
    persist_directories: Vec<String>,
    persist_files: Vec<String>,
    boot: Boot,
    persist_sources: PersistSources,
}

#[derive(Deserialize, PartialEq)]
struct Drv {
    toplevel: String,
    uki: String,
    pool: String,
}

#[derive(Deserialize)]
struct Daemon {
    load_credential: String,
    environment: Vec<String>,
}

#[derive(Deserialize)]
struct Opener {
    #[serde(rename = "type")]
    kind: String,
    load_credential: String,
    before: Vec<String>,
    required_by: Vec<String>,
}

#[derive(Deserialize)]
struct Boot {
    systemd_boot: bool,
    initrd_systemd: bool,
    esp_device: String,
    nix_options: Vec<String>,
    kernel_params: Vec<String>,
    uki_cmdline: String,
    initrd_modules: Vec<String>,
}

#[derive(Deserialize)]
struct PersistSources {
    enable: bool,
    before: Vec<String>,
    required_by: Vec<String>,
}

#[derive(Deserialize)]
struct Log {
    tcp_address: String,
    environment_file: String,
    after: Vec<String>,
    credential_load: String,
}

#[derive(Deserialize)]
struct Object {
    grace_days: u32,
}

#[derive(Deserialize)]
struct Builder {
    emulated_systems: Vec<String>,
    max_jobs: u32,
    cores: u32,
    repo: String,
    trusted: Vec<String>,
}

#[derive(Deserialize)]
struct Relocated {
    metal_toplevel: String,
    worker_toplevel: String,
}

fn workspace() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the palm crate sits in the workspace")
}

/// The evaluation inputs the toolchain hands the test runs: the flake's own
/// nixpkgs standing in for the lock's pin, and impermanence.
fn eval_input(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| {
        panic!("{name} is unset — the compose tests run in the dev shell or the nextest check")
    })
}

/// `nix eval --json` of one expression file, with the shared arguments.
/// `BELMONT_EVAL_STORE` set means no daemon is reachable — the nextest
/// sandbox — so evaluation instantiates into a scratch store of its own.
fn eval(file: &Path) -> serde_json::Value {
    let expr = format!(
        "import {file} {{ workspace = \"{ws}\"; nixpkgs = \"{nixpkgs}\"; \
         nixpkgsNarHash = \"{hash}\"; impermanence = \"{imp}\"; }}",
        file = file.display(),
        ws = workspace().display(),
        nixpkgs = eval_input("BELMONT_NIXPKGS"),
        hash = eval_input("BELMONT_NIXPKGS_HASH"),
        imp = eval_input("BELMONT_IMPERMANENCE"),
    );
    let mut cmd = Command::new("nix");
    // `--impure` grants the reads outside a flake — the workspace tree the
    // arguments name; the expression itself pins every input.
    cmd.args([
        "--extra-experimental-features",
        "nix-command",
        "eval",
        "--json",
        "--impure",
    ]);
    if std::env::var_os("BELMONT_EVAL_STORE").is_some() {
        // One store per expression file: concurrent tests never race the
        // same store's first initialisation.
        let scratch = std::env::temp_dir()
            .join("belmont-eval")
            .join(file.file_stem().expect("a named expression"));
        fs::create_dir_all(&scratch).expect("the scratch store");
        // Canonical, because a store path tolerates no symlinked ancestor —
        // darwin's /tmp is one.
        let scratch = scratch
            .canonicalize()
            .expect("the scratch store's real path");
        cmd.arg("--store").arg(scratch.join("store"));
        cmd.env("HOME", &scratch);
        cmd.env("XDG_CACHE_HOME", scratch.join("cache"));
    }
    let out = cmd
        .args(["--expr", &expr])
        .output()
        .expect("running nix eval");
    assert!(
        out.status.success(),
        "nix eval failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("nix eval emits json")
}

/// Everything the projection reads, digested: the workspace's nix tree and
/// the two protocol documents, plus the injected inputs. The digest names
/// the cache entry, so an edit anywhere in the surface is a fresh
/// evaluation and an untouched tree reads the memo.
fn inputs_digest() -> String {
    let ws = workspace();
    let mut files: Vec<PathBuf> = walkdir::WalkDir::new(ws)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            name != "target" && name != ".git"
        })
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(|e| e.path().to_path_buf())
        .filter(|p| {
            let rel = p.strip_prefix(ws).expect("walked under the workspace");
            let s = rel.to_string_lossy();
            s.ends_with(".nix")
                || s.starts_with("palm/tests/fixtures/compose/")
                || s.starts_with("protocol/") && s.ends_with(".json")
        })
        .collect();
    files.sort();
    let mut hash = sha2::Sha256::new();
    for path in files {
        hash.update(path.to_string_lossy().as_bytes());
        hash.update(fs::read(&path).expect("reading a projection input"));
    }
    for var in [
        "BELMONT_NIXPKGS",
        "BELMONT_NIXPKGS_HASH",
        "BELMONT_IMPERMANENCE",
    ] {
        hash.update(eval_input(var).as_bytes());
    }
    hex::encode(hash.finalize())
}

/// The projection, evaluated once across every test process: the cache file
/// is keyed by the inputs digest, and a file lock serialises the processes
/// so exactly one evaluates while the rest wait and read.
fn projection() -> &'static Projection {
    static PROJECTION: OnceLock<Projection> = OnceLock::new();
    PROJECTION.get_or_init(|| {
        let dir = workspace().join("target/belmont-compose");
        fs::create_dir_all(&dir).expect("the compose cache directory");
        let cache = dir.join(format!("{}.json", inputs_digest()));

        let guard = fs::File::create(dir.join("eval.lock")).expect("the eval lock");
        guard.lock().expect("locking the eval");
        let raw = match fs::read_to_string(&cache) {
            Ok(memo) => memo,
            Err(_) => {
                let fresh =
                    eval(&workspace().join("palm/tests/compose/projection.nix")).to_string();
                fs::write(&cache, &fresh).expect("writing the compose memo");
                fresh
            }
        };
        serde_json::from_str(&raw).expect("the projection deserializes")
    })
}

fn hosts() -> impl Iterator<Item = (&'static String, &'static Host)> {
    projection().hosts.iter()
}

// The whole fixture composes: every host reaches its three built attrs —
// the toplevel a deploy names, the uki and pool `palm build` assembles a
// disk from — and the fixture spans both architectures, so both are
// reached.
#[test]
fn every_host_composes_to_its_three_built_attrs() {
    let p = projection();
    assert_eq!(p.hosts.len(), 3);
    for (name, host) in hosts() {
        for drv in [&host.drv.toplevel, &host.drv.uki, &host.drv.pool] {
            assert!(drv.ends_with(".drv"), "{name}: {drv}");
        }
    }
    let systems: std::collections::BTreeSet<_> = p.hosts.values().map(|h| &h.system).collect();
    assert_eq!(
        systems.into_iter().collect::<Vec<_>>(),
        ["aarch64-linux", "x86_64-linux"]
    );
}

// What every member carries, whatever it holds: the daemon and the opener,
// the closure's word on where the log is, the builder's trusted half, and
// the boot credential read by the document's name — so a units sweep that
// drops the read or renames it fails here rather than on the machine.

#[test]
fn every_member_runs_the_daemon() {
    for (name, host) in hosts() {
        assert!(host.units.contains(&"belmont-nixos".into()), "{name}");
    }
}

#[test]
fn the_topology_reaches_every_members_config() {
    for (name, host) in hosts() {
        assert_eq!(host.topology_log, projection().topology.log, "{name}");
    }
}

#[test]
fn the_trusted_key_reaches_every_members_nix() {
    for (name, host) in hosts() {
        assert!(
            host.trusted_keys.contains(&projection().trusted[0]),
            "{name}"
        );
    }
}

#[test]
fn the_daemon_reads_the_boot_credential_by_name() {
    for (name, host) in hosts() {
        assert_eq!(host.daemon.load_credential, protocol::CREDENTIAL, "{name}");
    }
}

#[test]
fn the_mesh_port_is_open_on_every_member() {
    for (name, host) in hosts() {
        assert!(
            host.udp_ports.contains(&protocol::machine::MESH_PORT),
            "{name}"
        );
    }
}

#[test]
fn every_member_substitutes_through_its_own_cache() {
    let cache = format!("http://{}", protocol::machine::CACHE);
    for (name, host) in hosts() {
        assert!(host.substituters.contains(&cache), "{name}");
    }
}

// The opener: a real unit with its tmpfs root, ordered before every
// consumer of an opened path and required by each of them, over sealed
// files that each declare owner and group.

const CONSUMERS: [&str; 4] = [
    "belmont-nixos.service",
    "nix-daemon.service",
    "nix-optimise.service",
    "sshd.service",
];

#[test]
fn the_opener_is_a_oneshot_reading_the_boot_credential() {
    for (name, host) in hosts() {
        assert_eq!(host.opener.kind, "oneshot", "{name}");
        assert_eq!(host.opener.load_credential, protocol::CREDENTIAL, "{name}");
    }
}

#[test]
fn the_opener_orders_before_its_consumers_and_fails_them_with_it() {
    for (name, host) in hosts() {
        for unit in CONSUMERS {
            assert!(host.opener.before.contains(&unit.into()), "{name}: {unit}");
            assert!(
                host.opener.required_by.contains(&unit.into()),
                "{name}: {unit}"
            );
        }
    }
}

#[test]
fn the_secrets_root_rides_tmpfiles() {
    for (name, host) in hosts() {
        assert!(
            host.secret_root_rules
                .iter()
                .any(|r| r.starts_with("d /run/belmont-secrets ")),
            "{name}"
        );
    }
}

#[test]
fn every_member_holds_sealed_declarations() {
    for (name, host) in hosts() {
        assert!(!host.secret_targets.is_empty(), "{name}");
    }
}

#[test]
fn every_secret_opens_under_the_tmpfs_root() {
    for (name, host) in hosts() {
        for target in &host.secret_targets {
            assert!(
                target.starts_with("/run/belmont-secrets/"),
                "{name}: {target}"
            );
        }
    }
}

// One carrier: every host, wherever it is placed, boots the same way off
// the same layout — UEFI through systemd-stub, the ESP and the pool the
// lock declares, and a kernel that speaks on a console from its first line.

#[test]
fn every_member_boots_systemd_boot() {
    for (name, host) in hosts() {
        assert!(host.boot.systemd_boot, "{name}");
    }
}

#[test]
fn every_member_boots_the_systemd_initrd() {
    for (name, host) in hosts() {
        assert!(host.boot.initrd_systemd, "{name}");
    }
}

#[test]
fn the_esp_mounts_by_partlabel() {
    for (name, host) in hosts() {
        assert_eq!(host.boot.esp_device, "/dev/disk/by-partlabel/esp", "{name}");
    }
}

#[test]
fn the_store_binds_out_of_the_pool() {
    for (name, host) in hosts() {
        assert!(host.boot.nix_options.contains(&"bind".into()), "{name}");
    }
}

#[test]
fn every_member_speaks_on_a_console() {
    for (name, host) in hosts() {
        assert!(
            host.boot
                .kernel_params
                .iter()
                .any(|p| p.starts_with("console=tty")),
            "{name}"
        );
    }
}

// The persisted paths stage 2 is too late for bind in the initrd, and
// their sources are made before they mount: the uid/gid map the first
// activation writes lands on the pool, not on the tmpfs root a second boot
// shadows.
#[test]
fn the_persist_sources_run_before_their_mounts() {
    for (name, host) in hosts() {
        let sources = &host.persist_sources;
        assert!(sources.enable, "{name}");
        assert!(
            sources
                .required_by
                .contains(&"initrd-nixos-activation.service".into()),
            "{name}"
        );
        for mount in ["sysroot-var-lib-nixos.mount", "sysroot-var-log.mount"] {
            assert!(sources.before.contains(&mount.into()), "{name}: {mount}");
        }
    }
}

// File persistence is a feature's own declaration: the fixture's openssh
// fragment declares its host keys through belmont.persist, and the
// declaration reaches every member that composed the feature.
#[test]
fn the_ssh_feature_persists_its_own_host_keys() {
    for (name, host) in hosts() {
        assert!(
            host.persist_files
                .contains(&"/etc/ssh/ssh_host_ed25519_key".into()),
            "{name}"
        );
    }
}

// The log host: the broker bound where its client dials it, and the root
// credential it reads from a path something writes — rendered by a unit
// that asks for the boot credential by the document's name.

#[test]
fn the_log_host_runs_the_broker() {
    assert!(
        projection().hosts["metal"]
            .units
            .contains(&"belmont-log".into())
    );
}

#[test]
fn the_log_host_renders_the_brokers_credential() {
    assert!(
        projection().hosts["metal"]
            .units
            .contains(&"belmont-log-credential".into())
    );
}

#[test]
fn the_broker_binds_where_the_client_dials() {
    assert_eq!(projection().log.tcp_address, protocol::machine::LOG);
}

#[test]
fn the_broker_reads_its_rendered_environment() {
    assert_eq!(projection().log.environment_file, "/run/belmont-log/env");
}

#[test]
fn the_broker_waits_for_its_credential() {
    assert!(
        projection()
            .log
            .after
            .contains(&"belmont-log-credential.service".into())
    );
}

#[test]
fn the_credential_unit_reads_the_boot_credential_by_name() {
    assert_eq!(projection().log.credential_load, protocol::CREDENTIAL);
}

// The object host: the lock's retention window rendered, and the blobs no
// member can fetch back kept across a reboot.

#[test]
fn the_object_hosts_grace_window_is_the_locks() {
    assert_eq!(projection().object.grace_days, 7);
}

#[test]
fn the_object_store_persists() {
    assert!(
        projection().hosts["worker"]
            .persist_directories
            .contains(&"/var/lib/belmont-object".into())
    );
}

// The builder host: the emulation set is derived (every lock system but
// its own), the lock's knobs reach nix.settings, and the duty's gate and
// environment — the declared remote and the belmont source — are present.
// The object host holds no builder duty, so a gate reads an absence too:
// placement selects, and nothing else does.

#[test]
fn the_builders_emulation_set_is_derived() {
    assert_eq!(projection().builder.emulated_systems, ["x86_64-linux"]);
}

#[test]
fn the_builders_jobs_reach_nix_settings() {
    assert_eq!(projection().builder.max_jobs, 2);
}

#[test]
fn the_builders_cores_reach_nix_settings() {
    assert_eq!(projection().builder.cores, 4);
}

#[test]
fn the_builders_repo_is_the_locks() {
    assert_eq!(
        projection().builder.repo,
        "https://github.com/012-dev/fixture.git"
    );
}

// The trusted set reaches the duty whole, by the channel the topology
// takes: a builder derives only its own secret, so the other builders'
// public halves are the closure's word.
#[test]
fn the_trusted_set_reaches_the_builder_duty() {
    assert_eq!(projection().builder.trusted, projection().trusted);
}

#[test]
fn the_builder_host_carries_the_belmont_flake() {
    assert!(
        projection().hosts["metal"]
            .daemon
            .environment
            .contains(&"BELMONT_FLAKE".into())
    );
}

#[test]
fn a_worker_carries_no_belmont_flake() {
    assert!(
        !projection().hosts["worker"]
            .daemon
            .environment
            .contains(&"BELMONT_FLAKE".into())
    );
}

// The cloud guest, asserted where it matters: a headless machine whose
// only out-of-band door is the serial console has to reach it from the
// kernel's first line, and the cmdline that carries that rides inside the
// UKI — so the assertion is on the line systemd-stub embeds, not only on
// the option that feeds it. The platform's virtio disk is the other half;
// nothing else about this host differs from metal, and nothing reads the
// provider's metadata, because the credential is inside the image.

#[test]
fn the_cloud_console_rides_the_kernel_params() {
    assert!(
        projection().hosts["tenant"]
            .boot
            .kernel_params
            .contains(&"console=ttyS0,115200".into())
    );
}

#[test]
fn the_cloud_console_rides_the_uki_cmdline() {
    assert!(
        projection().hosts["tenant"]
            .boot
            .uki_cmdline
            .contains("console=ttyS0,115200")
    );
}

#[test]
fn the_cloud_initrd_carries_the_platforms_virtio() {
    let modules = &projection().hosts["tenant"].boot.initrd_modules;
    for module in ["virtio_blk", "virtio_scsi"] {
        assert!(modules.contains(&module.into()), "{module}");
    }
}

#[test]
fn the_cloud_host_runs_no_guest_agent() {
    assert!(
        !projection().hosts["tenant"]
            .units
            .contains(&"google-guest-agent".into())
    );
}

// Placement selects the plane's modules too, and this host holds none of
// them: no log broker, no object store, no builder duty.
#[test]
fn the_cloud_host_holds_no_plane_service() {
    assert!(
        !projection().hosts["tenant"]
            .units
            .contains(&"belmont-log".into())
    );
}

// The image a cloud host's entry records is palm's alone, and nix must
// never read it. If composition depended on it, the disk built from a lock
// would change the image name recorded in that lock, which would change
// the disk — the two would chase each other and every apply would plan a
// replacement. Proved by construction: the same lock with an image stamped
// on a host composes to the identical derivations.
#[test]
fn the_image_is_palms_alone() {
    let p = projection();
    assert!(p.tenant_stamped == p.hosts["tenant"].drv);
}

// Log transition (049) propagates: a cluster naming a different log host
// composes to a different closure, so relocating the role reaches every
// member as an ordinary deploy.
#[test]
fn a_relocated_log_recomposes_every_member() {
    let p = projection();
    assert_ne!(p.relocated.metal_toplevel, p.hosts["metal"].drv.toplevel);
    assert_ne!(p.relocated.worker_toplevel, p.hosts["worker"].drv.toplevel);
}

// The reading rules: a fragment defining one option in both classes must
// yield both definitions — the halves are merged by the module system, not
// by an attrset update that would keep the last one alone.
#[test]
fn a_fragments_two_class_halves_both_survive_the_merge() {
    let merged = eval(&workspace().join("palm/tests/compose/route-merge.nix"));
    let merged: Vec<String> = serde_json::from_value(merged).expect("a list of packages");
    for package in ["from-system", "from-nixos"] {
        assert!(merged.contains(&package.into()), "{package}");
    }
}
