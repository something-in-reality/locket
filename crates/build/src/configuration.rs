//! [`Configuration`]: everything nix and the host's process read of one host, of either class,
//! rendered as TOML. Evaluation passes it on standard input, `lib.compose` reads it with
//! `builtins.fromTOML`, and the host's module writes its `process` table into the closure as the
//! process's `--config`.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Name, UserName};
use lock::{Declaration, Host, InputName};
use nix::{FlakeRef, Platform};
use protocol::process::{Content, File, Process};
use serde::Serialize;

/// What `lib.compose` reads of one host: its name and platform, which decides its class, the
/// nixpkgs and nix-darwin pins, the release a NixOS host's state follows, its modules and
/// packages, the platforms it emulates, the files it links to their store copies, the guests it
/// runs, the hypervisor it runs on, the inputs its modules read, and [`Process`], what the host's
/// process reads.
///
/// The configuration holds what this host is and nothing of the rest of the cluster but its
/// guests and its hypervisor's users. The base system's configuration names no host, which TOML omits, and holds no role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Configuration {
    /// The host's name, its `networking.hostName`; absent on the base system.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Name>,
    /// The platform the system builds for.
    platform: Platform,
    /// The nixpkgs the system builds from, locked.
    nixpkgs: FlakeRef,
    /// The nix-darwin that composes a darwin system, locked; absent when the cluster declares
    /// no darwin host.
    #[serde(skip_serializing_if = "Option::is_none")]
    nix_darwin: Option<FlakeRef>,
    /// The NixOS release a NixOS host's state follows.
    state_version: String,
    /// The infra modules the host's imports hold.
    modules: Vec<String>,
    /// The packages the host's imports name.
    packages: BTreeSet<String>,
    /// The platforms the host builds for under emulation.
    emulated_systems: BTreeSet<Platform>,
    /// The managed files that link to their store copies.
    files: Vec<File>,
    /// The guests the host runs as their hypervisor.
    guests: Vec<Guest>,
    /// The hypervisor the host runs on as its guest; absent on a host with a machine of its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    hypervisor: Option<Hypervisor>,
    /// The inputs the host's modules read, each locked, by name.
    inputs: BTreeMap<InputName, FlakeRef>,
    /// What the host's process reads: its users, the managed files that hold a secret, and its
    /// roles.
    process: Process,
}

/// A guest as its hypervisor's configuration holds it: its name, and its memory and the size of
/// its disk, in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Guest {
    name: Name,
    memory: u64,
    disk: u64,
}

/// A guest's hypervisor as the guest's configuration holds it: the users whose homes it shares,
/// which the guest mounts at their paths on the hypervisor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Hypervisor {
    users: Vec<UserName>,
}

impl Configuration {
    /// Returns the configuration of `host`, a host of `declaration`: the base system's
    /// configuration on the host's platform, with the host's name, what its imports compose and
    /// its roles.
    pub(crate) fn host(declaration: &Declaration, host: &Host) -> Self {
        let (secrets, files) = host
            .files()
            .iter()
            .cloned()
            .partition(|file| matches!(file.content, Content::Secret(_)));
        Configuration {
            name: Some(host.name().clone()),
            modules: host.modules().to_vec(),
            packages: host.packages().clone(),
            emulated_systems: host.emulated_systems().clone(),
            files,
            guests: declaration
                .guests(host)
                .filter_map(|guest| {
                    let declared = guest.guest()?;
                    Some(Guest {
                        name: guest.name().clone(),
                        memory: declared.memory(),
                        disk: declared.disk(),
                    })
                })
                .collect(),
            hypervisor: declaration.hypervisor(host).map(|hypervisor| Hypervisor {
                users: hypervisor.users().to_vec(),
            }),
            inputs: host
                .inputs()
                .iter()
                .map(|(name, pin)| (name.clone(), FlakeRef::from(pin)))
                .collect(),
            process: Process {
                users: host.users().to_vec(),
                files: secrets,
                roles: declaration.topology().roles().held(host.name()).collect(),
            },
            ..Configuration::base(declaration, host.platform())
        }
    }

    /// Returns the base system's configuration: no host, on `platform`, from `declaration`'s
    /// pins and release.
    pub(crate) fn base(declaration: &Declaration, platform: Platform) -> Self {
        Configuration {
            name: None,
            platform,
            nixpkgs: FlakeRef::from(declaration.nixpkgs()),
            nix_darwin: declaration.nix_darwin().map(FlakeRef::from),
            state_version: declaration.state_version().to_owned(),
            modules: Vec::new(),
            packages: BTreeSet::new(),
            emulated_systems: BTreeSet::new(),
            files: Vec::new(),
            guests: Vec::new(),
            hypervisor: None,
            inputs: BTreeMap::new(),
            process: Process::default(),
        }
    }
}

impl std::fmt::Display for Configuration {
    /// Writes the configuration as TOML.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = toml::to_string(self).map_err(|_| std::fmt::Error)?;
        f.write_str(&text)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use lock::{Manifest, Pin, Secret, Update};

    use super::*;
    use crate::cluster::tests::{fixture_declaration, known_root};

    /// The renderings of lock's fixture cluster.
    fn here() -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "configuration"]
            .iter()
            .collect()
    }

    /// The cluster test's directory: its infra directory, and the renderings of its cluster.
    fn cluster_test() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cluster")
    }

    /// The cluster test's secrets and their plaintexts, as its first checkpoint seals them.
    const SECRETS: [(&str, &[u8]); 2] = [
        (
            "settings/reader/root/etc/reader/greeting.secret",
            b"first\n",
        ),
        ("users/tester/home/.token.secret", b"a token for tester"),
    ];

    /// Copies the directory `from` into `to`.
    fn copy(from: &Path, to: &Path) {
        for entry in fs::read_dir(from).expect("a directory") {
            let entry = entry.expect("an entry");
            let target = to.join(entry.file_name());
            if entry.file_type().expect("a type").is_dir() {
                fs::create_dir_all(&target).expect("a directory");
                copy(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), &target).expect("a copy");
            }
        }
    }

    /// Holds `configuration` to the committed rendering `name` in `dir`; `BLESS=1` rewrites it.
    fn known(dir: &Path, name: &str, configuration: &Configuration) {
        let path = dir.join(format!("{name}.toml"));
        let rendered = configuration.to_string();
        if std::env::var_os("BLESS").is_some() {
            fs::create_dir_all(dir).expect("the directory");
            fs::write(&path, &rendered).expect("blessing");
        }
        let committed = fs::read_to_string(&path).expect("the committed configuration");
        assert_eq!(
            committed,
            rendered,
            "{} is not the configuration; BLESS=1 rewrites it",
            path.display()
        );
    }

    // Each host of lock's fixture cluster, of both classes, renders its committed configuration,
    // and so does the base system.
    #[tokio::test]
    async fn configuration_is_the_known_answer() {
        let declaration = fixture_declaration().await;
        for host in declaration.hosts() {
            known(
                &here(),
                host.name().as_str(),
                &Configuration::host(&declaration, host),
            );
        }
        known(
            &here(),
            "base",
            &Configuration::base(&declaration, Platform::Aarch64Linux),
        );
    }

    // Each host of the cluster test's cluster renders its committed configuration under the
    // known-answer root, and so does the base system: nix/tests/cluster.nix composes from these
    // the images `belmont build` stamps in the test, so the test's `belmont` finds them built.
    // The committed secrets are what `belmont secret` seals of the test's plaintexts under that
    // root; `BLESS=1` seals them again.
    #[tokio::test]
    async fn cluster_tests_configuration_is_the_known_answer() {
        let infra = cluster_test().join("infra");
        if std::env::var_os("BLESS").is_some() {
            for (secret, plaintext) in SECRETS {
                let secret: Secret = secret.parse().expect("a secret's path");
                secret
                    .write(&known_root(), &infra, plaintext)
                    .expect("the sealed secret");
            }
        }
        let dir = tempfile::tempdir().expect("a directory");
        copy(&infra, dir.path());
        let declaration = Manifest::open(dir.path().join("clusters/test"))
            .expect("the cluster test's declaration")
            .lock(&known_root(), &Update::default(), async |_, reference| {
                Ok::<_, lock::Error>(Pin {
                    reference: reference.clone(),
                    locked: reference.clone(),
                })
            })
            .await
            .expect("the cluster test's declaration");
        let renderings = cluster_test().join("configuration");
        for host in declaration.hosts() {
            known(
                &renderings,
                host.name().as_str(),
                &Configuration::host(&declaration, host),
            );
        }
        known(
            &renderings,
            "base",
            &Configuration::base(&declaration, Platform::X86_64Linux),
        );
    }
}
