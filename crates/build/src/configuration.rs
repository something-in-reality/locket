//! [`Configuration`]: everything nix and a NixOS host's process read of one host, of either class,
//! rendered as TOML. Evaluation passes it on standard input, `lib.compose` reads it with
//! `builtins.fromTOML` as the value of the option tree `belmont`, and a NixOS host's module writes
//! its `process` table into the closure as the process's `--config`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use declaration::{Declaration, Host, Membership, StateVersion};
use identity::{Name, UserName};
use nix::Platform;
use protocol::process::{Content, File, Process};
use serde::Serialize;

use crate::builder;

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

/// What `lib.compose` reads of one host, the option tree `belmont`: its name, its platform, its
/// state version, the name of the directories of managed files, `home/`, which a module's store
/// copy leaves out, its modules, its users, the files it links to their store copies, its class
/// with what that class alone reads, and its cluster's membership. The cluster's inputs reach
/// `lib.compose` from the cluster's flake.
///
/// The configuration holds what this host is and nothing of the rest of the cluster but its
/// guests, the hypervisor it runs on, and the cluster's name and pinned identity. The base
/// system's configuration names no host and no membership, which TOML omits, and holds no role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Configuration {
    /// The host's name, its `networking.hostName`; absent on the base system.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Name>,
    /// The platform the system builds for.
    platform: Platform,
    /// The system's `system.stateVersion`, as `cluster.lock` records it.
    state_version: StateVersion,
    /// The name of the directories that hold managed files rather than module source, `home/`.
    files_directory: &'static str,
    /// The infrastructure modules the host's imports hold.
    modules: Vec<String>,
    /// The users the host carries.
    users: Vec<UserName>,
    /// The managed files that link to their store copies.
    files: Vec<File>,
    /// The host's class, `class` in TOML, and what the class alone reads.
    #[serde(flatten)]
    class: Class,
    /// The cluster the host belongs to, which its system installs as
    /// [`declaration::MEMBERSHIP`]; absent on the base system.
    #[serde(skip_serializing_if = "Option::is_none")]
    membership: Option<Membership>,
}

/// A host's class, as the module system names it, with the options of that class alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "class",
    rename_all = "kebab-case",
    rename_all_fields = "kebab-case"
)]
enum Class {
    /// A NixOS host: the platforms it builds for under emulation, the hypervisor it runs on when
    /// it is a guest, and [`Process`], what its process reads.
    Nixos {
        emulated_systems: BTreeSet<Platform>,
        #[serde(skip_serializing_if = "Option::is_none")]
        hypervisor: Option<Hypervisor>,
        process: Process,
    },
    /// A darwin host: the guests it runs, and the commands that switch it as root as sudoers
    /// states them ([`nix::System::sudoers_commands`]), which its primary user runs without a
    /// password. Its secrets are none of its system's: `belmont apply` on the Mac writes them.
    Darwin {
        guests: Vec<Guest>,
        switch_commands: Vec<String>,
    },
}

/// A guest as its hypervisor's configuration holds it: its name, its memory and the size of its
/// disk, in bytes, the path of the disk it boots from, the users both hosts carry, and the
/// folders, each a path relative to home, it shares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Guest {
    name: Name,
    memory: u64,
    disk: u64,
    image: PathBuf,
    users: Vec<UserName>,
    shares: Vec<String>,
}

/// A guest's hypervisor as the guest's configuration holds it: the users both hosts carry, and
/// the folders, each a path relative to home, the guest mounts below each of their homes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Hypervisor {
    users: Vec<UserName>,
    shares: Vec<String>,
}

/// Returns the users both `guest` and its hypervisor `hypervisor` carry, in the guest's order:
/// the users whose folders the guest may mount.
fn shared(guest: &Host, hypervisor: &Host) -> Vec<UserName> {
    guest
        .users()
        .iter()
        .filter(|user| hypervisor.users().contains(user))
        .cloned()
        .collect()
}

impl Configuration {
    /// Returns the configuration of `host`, a host of `declaration` of state version
    /// `state_version`: what its imports compose, and of its class, on a NixOS host its process,
    /// which opens its secrets, and the hypervisor it runs on, and on a darwin host its guests.
    pub(crate) fn host(
        declaration: &Declaration,
        host: &Host,
        state_version: StateVersion,
    ) -> Self {
        let (secrets, files): (Vec<File>, Vec<File>) = host
            .files()
            .iter()
            .cloned()
            .partition(|file| matches!(file.content, Content::Secret(_)));
        let shares = |guest: &declaration::Guest| guest.shares().map(str::to_owned).collect();
        let class = match host.class() {
            declaration::Class::Nixos => Class::Nixos {
                emulated_systems: builder::emulated_systems(declaration, host),
                hypervisor: declaration.hypervisor(host).zip(host.guest()).map(
                    |(hypervisor, guest)| Hypervisor {
                        users: shared(host, hypervisor),
                        shares: shares(guest),
                    },
                ),
                process: Process {
                    users: host.users().to_vec(),
                    files: secrets,
                    roles: declaration.topology().roles().held(host.name()).collect(),
                },
            },
            declaration::Class::Darwin => Class::Darwin {
                guests: declaration
                    .guests(host)
                    .filter_map(|guest| {
                        let declared = guest.guest()?;
                        Some(Guest {
                            name: guest.name().clone(),
                            memory: declared.memory(),
                            disk: declared.disk(),
                            image: disk(guest.name()),
                            users: shared(guest, host),
                            shares: shares(declared),
                        })
                    })
                    .collect(),
                switch_commands: nix::System::sudoers_commands(),
            },
        };
        Configuration {
            name: Some(host.name().clone()),
            platform: host.platform(),
            state_version,
            files_directory: declaration::HOME,
            modules: host.modules().to_vec(),
            users: host.users().to_vec(),
            files,
            class,
            membership: Some(declaration.membership()),
        }
    }

    /// Returns the base system's configuration: no host, on `platform`, a Linux platform, of
    /// state version `state_version`, the one of the host that boots it.
    pub(crate) fn base(platform: Platform, state_version: StateVersion) -> Self {
        Configuration {
            name: None,
            platform,
            state_version,
            files_directory: declaration::HOME,
            modules: Vec::new(),
            users: Vec::new(),
            files: Vec::new(),
            class: Class::Nixos {
                emulated_systems: BTreeSet::new(),
                hypervisor: None,
                process: Process::default(),
            },
            membership: None,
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

    use declaration::Secret;

    use super::*;
    use crate::flake::tests::{copy, fixture_declaration, known_root};

    /// The renderings of declaration's fixture cluster.
    fn renderings() -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "configuration"]
            .iter()
            .collect()
    }

    /// The cluster test's directory: its infrastructure directory, and the renderings of its
    /// cluster.
    fn cluster_test() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cluster")
    }

    /// The cluster test's secrets and their plaintexts, as its first checkpoint seals them.
    const SECRETS: [(&str, &[u8]); 2] = [
        ("modules/reader/home/greeting.secret", b"first\n"),
        ("users/tester/home/.token.secret", b"a token for tester"),
    ];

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

    /// Returns `host`'s state version, which `cluster.lock` records.
    fn recorded(declaration: &Declaration, host: &Host) -> StateVersion {
        declaration
            .state_version(host)
            .cloned()
            .expect("cluster.lock records the host's state version")
    }

    // Each host of declaration's fixture cluster, of both classes, renders its committed
    // configuration with the state version cluster.lock records, and so does the base system.
    // Each host's `membership` table reads back as the cluster's membership, which its system
    // installs as declaration::MEMBERSHIP.
    #[test]
    fn configuration_is_the_known_answer() {
        let declaration = fixture_declaration();
        for host in declaration.hosts() {
            let configuration =
                Configuration::host(&declaration, host, recorded(&declaration, host));
            known(&renderings(), host.name().as_str(), &configuration);
            let rendered: toml::Table = configuration.to_string().parse().expect("a document");
            let membership = rendered["membership"].clone().try_into::<Membership>();
            assert_eq!(membership.expect("a membership"), declaration.membership());
        }
        let release = StateVersion::Release("26.11".to_owned());
        known(
            &renderings(),
            "base",
            &Configuration::base(Platform::Aarch64Linux, release),
        );
    }

    // Each host of the cluster test's cluster renders its committed configuration under the
    // known-answer root, and so does the base system: nix/tests/cluster.nix composes from these
    // the images `belmont build` stamps in the test, so the test's `belmont` finds them built. Its
    // cluster.lock records no host, so the test's `belmont` records nixpkgs' release, which
    // cluster.nix composes these with in place of the state version they hold.
    // The committed secrets are what `belmont secret` seals of the test's plaintexts under that
    // root; `BLESS=1` seals them again.
    #[test]
    fn cluster_tests_configuration_is_the_known_answer() {
        let infrastructure = cluster_test().join("infrastructure");
        if std::env::var_os("BLESS").is_some() {
            for (secret, plaintext) in SECRETS {
                let secret: Secret = secret.parse().expect("a secret's path");
                secret
                    .write(&known_root(), &infrastructure, plaintext)
                    .expect("the sealed secret");
            }
        }
        let dir = tempfile::tempdir().expect("a directory");
        copy(&infrastructure, dir.path());
        let declaration = Declaration::open(dir.path().join("clusters/test"), &known_root())
            .expect("the cluster test's declaration");
        let renderings = cluster_test().join("configuration");
        let release = StateVersion::Release("26.11".to_owned());
        for host in declaration.hosts() {
            let configuration = Configuration::host(&declaration, host, release.clone());
            known(&renderings, host.name().as_str(), &configuration);
        }
        known(
            &renderings,
            "base",
            &Configuration::base(Platform::X86_64Linux, release),
        );
    }
}
