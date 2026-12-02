//! [`Configuration`]: everything nix and a host's process read of one host, of either class,
//! rendered as TOML. Evaluation passes it on standard input, `lib.compose` reads it with
//! `builtins.fromTOML` as the value of the option tree `belmont`, and the host's module writes its
//! `process` table into the closure as the process's `--config`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use declaration::{Declaration, Host, Machine, Membership, Port, Protocol, StateVersion};
use identity::{Name, UserName};
use nix::Platform;
use protocol::process::{Content, File, Process};
use serde::Serialize;

use crate::builder;

/// The directory of a hypervisor's guests, which the hypervisor's system creates at activation:
/// each guest's own directory, `<name>/`, and its configuration, `<name>.toml`.
pub const GUESTS: &str = "/var/lib/belmont/guests";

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
    /// A NixOS host: the platforms it builds for under emulation, whether it is a Compute Engine
    /// instance, the ports it serves to the internet ([`ports`]), the hypervisor it runs on when
    /// it is a guest, and [`Process`], what its process reads.
    Nixos {
        emulated_systems: BTreeSet<Platform>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        google_cloud: bool,
        ports: Vec<Ports>,
        #[serde(skip_serializing_if = "Option::is_none")]
        hypervisor: Option<Hypervisor>,
        process: Process,
    },
    /// A darwin host: the guests it runs, the commands that switch it as root as sudoers states
    /// them ([`nix::System::sudoers_commands`]), which its primary user runs without a password,
    /// and [`Process`], what its process reads.
    Darwin {
        guests: Vec<Guest>,
        switch_commands: Vec<String>,
        process: Process,
    },
}

/// A guest as its hypervisor's configuration holds it: its name, its memory and the size of its
/// disk, in bytes, the path of the disk it boots from, the users both hosts carry, the folders,
/// each a path relative to home, it shares, and whether it runs with nested virtualization and
/// whether it has sound, each omitted when it does not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
struct Guest {
    name: Name,
    memory: u64,
    disk: u64,
    image: PathBuf,
    users: Vec<UserName>,
    shares: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    nested_virtualization: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    sound: bool,
}

/// Ports a NixOS host serves to the internet, as its firewall's `allowed<Protocol>PortRanges`
/// takes them: the protocol, and the first and last port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Ports {
    protocol: String,
    from: u16,
    to: u16,
}

impl From<&Port> for Ports {
    fn from(port: &Port) -> Self {
        Ports {
            protocol: port.protocol().to_string(),
            from: *port.ports().start(),
            to: *port.ports().end(),
        }
    }
}

/// Returns the ports a NixOS host serves to the internet: the hosts' UDP port
/// ([`protocol::Relay::PORT`]), which its endpoint binds, so a peer's first packet reaches it with
/// no relay, then `declared`.
fn ports(declared: &[Port]) -> Vec<Ports> {
    let endpoint = Port::new(Protocol::Udp, protocol::Relay::PORT);
    std::iter::once(&endpoint)
        .chain(declared)
        .map(Ports::from)
        .collect()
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
    /// `state_version`: what its imports compose, its process, which opens its secrets, and of
    /// its class, on a NixOS host the hypervisor it runs on, and on a darwin host its guests.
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
        let roles = declaration.topology().roles();
        let process = Process {
            users: host.users().to_vec(),
            files: secrets,
            roles: roles.held(host.name()).collect(),
            log: (roles.log() == host.name()).then(|| declaration.log().clone()),
        };
        let class = match host.class() {
            declaration::Class::Nixos => Class::Nixos {
                emulated_systems: builder::emulated_systems(declaration, host),
                google_cloud: matches!(host.machine(), Machine::Cloud(_)),
                ports: ports(host.ports()),
                hypervisor: match (host.machine(), declaration.hypervisor(host)) {
                    (Machine::Guest(guest), Some(hypervisor)) => Some(Hypervisor {
                        users: shared(host, hypervisor),
                        shares: shares(guest),
                    }),
                    _ => None,
                },
                process,
            },
            declaration::Class::Darwin => Class::Darwin {
                guests: declaration
                    .guests(host)
                    .filter_map(|guest| {
                        let Machine::Guest(declared) = guest.machine() else {
                            return None;
                        };
                        Some(Guest {
                            name: guest.name().clone(),
                            memory: declared.memory(),
                            disk: declared.disk(),
                            image: disk(guest.name()),
                            users: shared(guest, host),
                            shares: shares(declared),
                            nested_virtualization: declared.nested_virtualization(),
                            sound: declared.sound(),
                        })
                    })
                    .collect(),
                switch_commands: nix::System::sudoers_commands(),
                process,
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
                google_cloud: false,
                ports: ports(&[]),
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
    use crate::flake::tests::{copy, fixture, fixture_declaration, known_root};

    /// The renderings of declaration's fixture cluster.
    fn renderings() -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "configuration"]
            .iter()
            .collect()
    }

    /// The cluster test's directory: its declaration, and the renderings of its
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

    /// Returns `host`'s state version, which the declaration states.
    fn stated(host: &Host) -> StateVersion {
        host.state_version()
            .cloned()
            .expect("the declaration states the host's state version")
    }

    // Each host of declaration's fixture cluster, of both classes, renders its committed
    // configuration with the state version the declaration states, and so does the base system.
    // Each host's `membership` table reads back as the cluster's membership, which its system
    // installs as declaration::MEMBERSHIP.
    #[test]
    fn configuration_is_the_known_answer() {
        let declaration = fixture_declaration();
        for host in declaration.hosts() {
            let configuration = Configuration::host(&declaration, host, stated(host));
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
    // the images `belmont build` stamps in the test, so the test's `belmont` finds them built. The
    // test's cluster file states a release, which cluster.nix replaces with nixpkgs' and composes
    // these with in place of the state version they hold.
    // The committed secrets are what `belmont seal` seals of the test's plaintexts under that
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
        let declaration = Declaration::open(dir.path().join("clusters/test.toml"), &known_root())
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

    // A cloud host renders that it is a Compute Engine instance, and the hosts' UDP port, then
    // each port it serves, as a range of its protocol; a host that is no cloud host renders the
    // hosts' UDP port alone, as the fixture's renderings hold.
    #[test]
    fn a_cloud_hosts_configuration_names_its_instance_and_ports() {
        let declaration = tempfile::tempdir().expect("a directory");
        copy(&fixture(), declaration.path());
        let file = declaration.path().join("clusters/dev.toml");
        let manifest = fs::read_to_string(&file).expect("the cluster's file");
        let plain = "[hosts.dev-5]\nsystem        = \"aarch64-linux\"\n";
        let cloud = "[hosts.dev-5]\nsystem = { project = \"acme-infra\", zone = \"us-central1-a\", \
                     machine-type = \"c4a-standard-4\", disk = \"64GiB\" }\n\
                     ports = [\"443/tcp\", \"60000-61000/udp\"]\n";
        assert!(
            manifest.contains(plain),
            "the cluster's file states `{plain}`"
        );
        fs::write(&file, manifest.replacen(plain, cloud, 1)).expect("the file");
        let declaration = Declaration::open(&file, &known_root()).expect("the edited fixture");
        let host = declaration
            .host(&"dev-5".parse().expect("a name"))
            .expect("the host");
        let rendered = Configuration::host(&declaration, host, stated(host));
        let rendered: toml::Table = rendered.to_string().parse().expect("a document");
        assert_eq!(rendered["google-cloud"], toml::Value::Boolean(true));
        assert_eq!(
            rendered["ports"].to_string(),
            r#"[{ from = 23566, protocol = "udp", to = 23566 }, { from = 443, protocol = "tcp", to = 443 }, { from = 60000, protocol = "udp", to = 61000 }]"#
        );
    }

    // A guest with nested virtualization and sound renders both among its hypervisor's guests;
    // one without renders neither key, as the fixture's renderings hold.
    #[test]
    fn a_guest_with_nested_virtualization_and_sound_renders_them_on_its_hypervisor() {
        let declaration = tempfile::tempdir().expect("a directory");
        copy(&fixture(), declaration.path());
        let file = declaration.path().join("clusters/dev.toml");
        let manifest = fs::read_to_string(&file).expect("the cluster's file");
        let shares = "shares = [\"code\", \".config/belmont\"] }";
        assert!(
            manifest.contains(shares),
            "the cluster's file states `{shares}`"
        );
        let nested = manifest.replacen(
            shares,
            "shares = [\"code\", \".config/belmont\"], nested-virtualization = true, sound = true }",
            1,
        );
        fs::write(&file, nested).expect("the file");
        let declaration = Declaration::open(&file, &known_root()).expect("the edited fixture");
        let laptop = declaration
            .host(&"laptop".parse().expect("a name"))
            .expect("the host");
        let rendered = Configuration::host(&declaration, laptop, stated(laptop));
        let rendered: toml::Table = rendered.to_string().parse().expect("a document");
        for key in ["nested-virtualization", "sound"] {
            assert_eq!(
                rendered["guests"][0][key],
                toml::Value::Boolean(true),
                "{key}"
            );
        }
    }
}
