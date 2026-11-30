//! [`Configuration`]: everything nix and a NixOS host's process read of one host, of either class,
//! rendered as TOML. Evaluation passes it on standard input, `lib.compose` reads it with
//! `builtins.fromTOML`, and a NixOS host's module writes its `process` table into the closure as
//! the process's `--config`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use identity::{Name, UserName};
use lock::{Class, Declaration, Host};
use nix::Platform;
use protocol::process::{Content, File, Process};
use serde::Serialize;

/// The directory of a hypervisor's guests, each in its own directory `<name>/`, which the
/// hypervisor's system creates at activation.
const GUESTS: &str = "/var/lib/belmont/guests";

/// Returns the path of the disk the guest `name` boots from on its hypervisor: the image
/// `belmont build <guest>` writes there, and the path the hypervisor's configuration names for the
/// guest's service.
#[must_use]
pub fn disk(name: &Name) -> PathBuf {
    Path::new(GUESTS).join(name.as_str()).join("disk.raw")
}

/// What `lib.compose` reads of one host: its name and platform, which decides its class, the
/// release a NixOS host's state follows, its modules, its users, the platforms it emulates, the
/// files it links to their store copies, the guests it runs, the hypervisor it runs on and the
/// folders it shares from it, and on a NixOS host [`Process`], what the host's process reads. A
/// darwin host has no process, and its secrets are none of its system's: `belmont apply` on the
/// Mac writes them. The cluster's inputs reach `lib.compose` from the cluster's flake.
///
/// The configuration holds what this host is and nothing of the rest of the cluster but its
/// guests and its hypervisor's users. The base system's configuration names no host, which TOML
/// omits, and holds no role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Configuration {
    /// The host's name, its `networking.hostName`; absent on the base system.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Name>,
    /// The platform the system builds for.
    platform: Platform,
    /// The NixOS release a NixOS host's state follows.
    state_version: String,
    /// The infra modules the host's imports hold.
    modules: Vec<String>,
    /// The users the host carries, each a normal user with a home.
    users: Vec<UserName>,
    /// The platforms the host builds for under emulation.
    emulated_systems: BTreeSet<Platform>,
    /// The folders below each of its hypervisor's users' homes a guest shares; absent on a host
    /// with a machine of its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    shares: Option<Vec<String>>,
    /// The managed files that link to their store copies.
    files: Vec<File>,
    /// The guests the host runs as their hypervisor.
    guests: Vec<Guest>,
    /// The hypervisor the host runs on as its guest; absent on a host with a machine of its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    hypervisor: Option<Hypervisor>,
    /// What a NixOS host's process reads: its users, the managed files that hold a secret, and
    /// its roles; absent on a darwin host.
    #[serde(skip_serializing_if = "Option::is_none")]
    process: Option<Process>,
}

/// A guest as its hypervisor's configuration holds it: its name, its memory and the size of its
/// disk, in bytes, the path of the disk it boots from, and the folders of the homes of its
/// hypervisor's users it shares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Guest {
    name: Name,
    memory: u64,
    disk: u64,
    image: PathBuf,
    users: Vec<UserName>,
    shares: Vec<String>,
}

/// A guest's hypervisor as the guest's configuration holds it: the users whose homes' folders it
/// shares, which the guest mounts at their paths on the hypervisor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Hypervisor {
    users: Vec<UserName>,
}

impl Configuration {
    /// Returns the configuration of `host`, a host of `declaration`: the base system's
    /// configuration on the host's platform, with the host's name, what its imports compose, its
    /// guests or its hypervisor, and on a NixOS host its process, which opens its secrets.
    pub(crate) fn host(declaration: &Declaration, host: &Host) -> Self {
        let (secrets, files): (Vec<File>, Vec<File>) = host
            .files()
            .iter()
            .cloned()
            .partition(|file| matches!(file.content, Content::Secret(_)));
        let process = (host.class() == Class::Nixos).then(|| Process {
            users: host.users().to_vec(),
            files: secrets,
            roles: declaration.topology().roles().held(host.name()).collect(),
        });
        let shares = |guest: &lock::Guest| guest.shares().map(str::to_owned).collect();
        Configuration {
            name: Some(host.name().clone()),
            modules: host.modules().to_vec(),
            users: host.users().to_vec(),
            emulated_systems: host.emulated_systems().clone(),
            shares: host.guest().map(shares),
            files,
            guests: declaration
                .guests(host)
                .filter_map(|guest| {
                    let declared = guest.guest()?;
                    Some(Guest {
                        name: guest.name().clone(),
                        memory: declared.memory(),
                        disk: declared.disk(),
                        image: disk(guest.name()),
                        users: host.users().to_vec(),
                        shares: shares(declared),
                    })
                })
                .collect(),
            hypervisor: declaration.hypervisor(host).map(|hypervisor| Hypervisor {
                users: hypervisor.users().to_vec(),
            }),
            process,
            ..Configuration::base(declaration, host.platform())
        }
    }

    /// Returns the base system's configuration: no host, on `platform`, from `declaration`'s
    /// release.
    pub(crate) fn base(declaration: &Declaration, platform: Platform) -> Self {
        Configuration {
            name: None,
            platform,
            state_version: declaration.state_version().to_owned(),
            modules: Vec::new(),
            users: Vec::new(),
            emulated_systems: BTreeSet::new(),
            shares: None,
            files: Vec::new(),
            guests: Vec::new(),
            hypervisor: None,
            process: Some(Process::default()),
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

    use lock::{Manifest, Secret};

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
        ("modules/reader/home/greeting.secret", b"first\n"),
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

    // A guest's disk is `disk.raw` in its own directory.
    #[test]
    fn guests_disk_is_below_its_directory() {
        let dev: Name = "dev".parse().expect("a name");
        assert_eq!(
            disk(&dev),
            Path::new("/var/lib/belmont/guests/dev/disk.raw")
        );
    }

    // Each host of lock's fixture cluster, of both classes, renders its committed configuration,
    // and so does the base system.
    #[test]
    fn configuration_is_the_known_answer() {
        let declaration = fixture_declaration();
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
    #[test]
    fn cluster_tests_configuration_is_the_known_answer() {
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
            .lock(&known_root())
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
