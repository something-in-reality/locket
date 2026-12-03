//! [`Configuration`]: everything nix and a host's process read of one host, of either class,
//! rendered as TOML. Evaluation passes it on standard input, `lib.compose` reads it with
//! `builtins.fromTOML` as the value of the option tree `locket`, and the host's module writes its
//! `process` table, with the secrets the host reads of its `readable` ones, into the closure as
//! the process's `--config`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use declaration::{Host, Locket, Machine, Membership, Readable, StateVersion};
use identity::{Name, UserName};
use nix::Platform;
use protocol::process::{File, Gateway, Process, RekeyedSecret, Route, Secrets};
use serde::Serialize;

use crate::builder;

/// The directory of a hypervisor's guests, which the hypervisor's system creates at activation:
/// each guest's own directory, `<name>/`, and its configuration, `<name>.toml`.
pub const GUESTS: &str = "/var/lib/locket/guests";

/// Returns the path of the disk the guest `name` boots from on its hypervisor: the image
/// `locket deploy` on its hypervisor writes there, and the path the hypervisor's configuration names for the
/// guest's service.
#[must_use]
pub fn disk(name: &Name) -> PathBuf {
    Path::new(GUESTS).join(name.as_str()).join("disk.raw")
}

/// What `lib.compose` reads of one host, the option tree `locket`: its name, its platform, its
/// state version, the name of the directories of managed files, `home/`, which a module's store
/// copy leaves out, its modules, its users, the files it links to their store copies, the
/// secrets it may read, its class
/// with what that class alone reads, and its locket's membership. The locket's inputs reach `lib.compose` from the locket's flake.
///
/// The configuration holds what this host is and nothing of the rest of the locket but its
/// guests, the hypervisor it runs on, the locket's name and pinned identity, and on NixOS the
/// numbers of the locket's Google Cloud projects. The base
/// system's configuration names no host and no membership, which TOML omits, and holds no role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Configuration {
    /// The host's name, its `networking.hostName`; absent on the base system.
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<Name>,
    /// The platform the system builds for.
    platform: Platform,
    /// The system's `system.stateVersion`, as the locket's file states it.
    state_version: StateVersion,
    /// The infrastructure modules the host's imports hold.
    modules: Vec<String>,
    /// The users the host carries.
    users: Vec<UserName>,
    /// The managed files, each linked to its store copy.
    files: Vec<File>,
    /// Every secret the host may read, each rekeyed for it; `lib.compose` adds those its
    /// configuration names to the process's secrets, and no other reaches the closure.
    readable: Readable<RekeyedSecret>,
    /// The apps the host runs, by name; `lib.compose` adds each one's component and composes
    /// them into the process's `apps`. Absent when it runs none.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    apps: BTreeMap<Name, App>,
    /// The host's class, `class` in TOML, and what the class alone reads.
    #[serde(flatten)]
    class: Class,
    /// The locket the host belongs to, which its system installs as
    /// [`declaration::MEMBERSHIP`]; absent on the base system.
    #[serde(skip_serializing_if = "Option::is_none")]
    membership: Option<Membership>,
}

/// An app as the host's configuration holds it: the domain it answers at, as its file
/// `apps/<app>.nix` states it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct App {
    #[serde(skip_serializing_if = "Option::is_none")]
    domain: Option<String>,
}

/// A host's class, as the module system names it, with the options of that class alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "class",
    rename_all = "kebab-case",
    rename_all_fields = "kebab-case"
)]
enum Class {
    /// A NixOS host: the platforms it builds for under emulation, the UDP port its endpoint binds
    /// ([`protocol::Relay::PORT`]), which its firewall admits so a peer's first packet reaches it
    /// with no relay, the locket's Google Cloud projects by id, whose numbers the audiences of
    /// its buckets' tokens name, the hypervisor it runs on when it is a guest, and [`Process`],
    /// what its process reads.
    Nixos {
        emulated_systems: BTreeSet<Platform>,
        port: u16,
        google_cloud: BTreeMap<String, Project>,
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
/// each a path relative to home, it shares, and whether it runs with nested virtualization,
/// omitted when it does not. `lib.compose` adds its devices from the guest's own system.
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
}

/// A Google Cloud project as a NixOS host's configuration holds it: the number its account file
/// states.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Project {
    number: u64,
}

/// A guest's hypervisor as the guest's configuration holds it: the users both hosts carry, and
/// the folders, each a path relative to home, the guest mounts below each of their homes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Hypervisor {
    users: Vec<UserName>,
    shares: Vec<String>,
}

/// Returns what the process of `host`, a host of `declaration`, reads of it but its secrets, its
/// listeners and its apps, which `lib.compose` adds: its users, the roles it holds, on the log's
/// host the log's credential, on the gateway's host what it serves, and on a store host running
/// in the project of `[locket] bucket` its bucket.
#[must_use]
pub fn process(declaration: &Locket, host: &Host) -> Process {
    let roles = declaration.topology().roles();
    let gateway = declaration
        .gateway()
        .filter(|gateway| gateway.name() == host.name());
    Process {
        users: host.users().to_vec(),
        secrets: Secrets::default(),
        roles: roles.held(host.name()).collect(),
        log: (roles.log() == host.name()).then(|| declaration.log().clone()),
        gateway: gateway.map(|_| self::gateway(declaration)),
        listeners: Vec::new(),
        bucket: declaration.bucket(host),
        apps: BTreeMap::new(),
    }
}

/// Returns the apps `host`, a host of `declaration`, runs, by name, each with its domain.
fn apps(declaration: &Locket, host: &Host) -> BTreeMap<Name, App> {
    let apps = host.apps().iter().map(|name| {
        let declared = &declaration.apps()[name];
        let app = App {
            domain: declared.domain().map(|domain| domain.as_str().to_owned()),
        };
        (name.name().clone(), app)
    });
    apps.collect()
}

/// Returns what the gateway of `declaration` serves: each app's `domain`, with the hosts that run
/// the app, and each host's id; `lib.compose` adds each host's listeners.
fn gateway(declaration: &Locket) -> Gateway {
    let mut routes = BTreeMap::new();
    for (app, declared) in declaration.apps() {
        let Some(domain) = declared.domain() else {
            continue;
        };
        let runs = |host: &&Host| host.apps().contains(app);
        let hosts: Vec<_> = declaration
            .hosts()
            .filter(runs)
            .map(|host| host.name().clone())
            .collect();
        if !hosts.is_empty() {
            let route = Route {
                app: app.as_str().to_owned(),
                hosts,
            };
            routes.insert(domain.as_str().to_owned(), route);
        }
    }
    Gateway {
        hosts: declaration.topology().hosts().clone(),
        routes,
        listeners: BTreeMap::new(),
    }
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
    pub(crate) fn host(declaration: &Locket, host: &Host, state_version: StateVersion) -> Self {
        let shares = |guest: &declaration::Guest| guest.shares().map(str::to_owned).collect();
        let process = process(declaration, host);
        let class = match host.class() {
            declaration::Class::Nixos => Class::Nixos {
                emulated_systems: builder::emulated_systems(declaration, host),
                port: protocol::Relay::PORT,
                google_cloud: (declaration.projects().iter())
                    .map(|(id, &number)| (id.clone(), Project { number }))
                    .collect(),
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
            modules: host.modules().to_vec(),
            users: host.users().to_vec(),
            files: host.files().to_vec(),
            readable: host.secrets().clone(),
            apps: apps(declaration, host),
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
            modules: Vec::new(),
            users: Vec::new(),
            files: Vec::new(),
            readable: Readable::default(),
            apps: BTreeMap::new(),
            class: Class::Nixos {
                emulated_systems: BTreeSet::new(),
                port: protocol::Relay::PORT,
                google_cloud: BTreeMap::new(),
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

/// What `lib.locket` reads of the locket, rendered as TOML: the parts of the modules
/// `[locket] modules` lists, whose `locket` module states what the locket holds beside its hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct LocketConfiguration<'a> {
    /// The parts, declaration-relative.
    modules: &'a [String],
}

impl<'a> LocketConfiguration<'a> {
    /// Returns the configuration of `declaration`.
    pub(crate) fn new(declaration: &'a Locket) -> Self {
        LocketConfiguration {
            modules: declaration.modules(),
        }
    }
}

impl std::fmt::Display for LocketConfiguration<'_> {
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

    use super::*;
    use crate::flake::tests::{copy, fixture, fixture_declaration, known_root};

    /// The renderings of declaration's fixture locket.
    fn renderings() -> PathBuf {
        [env!("CARGO_MANIFEST_DIR"), "tests", "configuration"]
            .iter()
            .collect()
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
        assert_eq!(disk(&dev), Path::new("/var/lib/locket/guests/dev/disk.raw"));
    }

    /// Returns `host`'s state version, which the declaration states.
    fn stated(host: &Host) -> StateVersion {
        host.state_version()
            .cloned()
            .expect("the declaration states the host's state version")
    }

    // Each host of declaration's fixture locket, of both classes, renders its committed
    // configuration with the state version the declaration states, and so does the base system.
    // Each host's `membership` table reads back as the locket's membership, which its system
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

    // The gateway's host alone renders `gateway`: each app's domain with the app and the hosts
    // that run it; an app without a domain, or that no host runs, has no route. Each host renders
    // the apps it runs with their domains.
    #[test]
    fn the_gateway_renders_each_apps_domain_and_hosts() {
        let declaration = tempfile::tempdir().expect("a directory");
        copy(&fixture(), declaration.path());
        let apps = declaration.path().join("apps");
        fs::create_dir_all(&apps).expect("apps/");
        for (app, domain) in [
            ("site", "domain = \"example.org\";"),
            ("idle", ""),
            ("unrun", "domain = \"unrun.example.org\";"),
        ] {
            let text = format!("{{ source = \"github:o/{app}\"; {domain} }}\n");
            fs::write(apps.join(format!("{app}.nix")), text).expect("an app");
        }
        let accounts = declaration.path().join("accounts");
        fs::create_dir_all(accounts.join("cloudflare")).expect("the provider");
        fs::write(accounts.join("cloudflare/example.org.toml"), "").expect("the zone");
        fs::create_dir_all(accounts.join("google-cloud")).expect("the provider");
        fs::write(
            accounts.join("google-cloud/acme-infra.toml"),
            "number = 123456789012\n",
        )
        .expect("the project");
        let file = declaration.path().join("chain/dev.toml");
        let manifest = fs::read_to_string(&file).expect("the locket's file");
        let manifest = manifest
            .replacen("[roles]\n", "[roles]\ngateway = [\"edge\"]\n", 1)
            .replacen(
                "[hosts.dev-5]\n",
                "[hosts.dev-5]\napps = [\"site\", \"idle\"]\n",
                1,
            )
            + "\n[hosts.edge]\nsystem = { project = \"acme-infra\", zone = \"us-central1-a\", \
               machine-type = \"c4a-standard-1\", disk = \"20GiB\" }\napps = [\"site\"]\n";
        fs::write(&file, manifest).expect("the file");
        let declaration = Locket::open(&file, &known_root()).expect("the edited fixture");
        let host = |name: &str| {
            declaration
                .host(&name.parse().expect("a name"))
                .expect("a host")
        };
        let name = |name: &str| name.parse::<Name>().expect("a name");
        let gateway = process(&declaration, host("edge"))
            .gateway
            .expect("the gateway's");
        let route = Route {
            app: "site".to_owned(),
            hosts: vec![name("dev-5"), name("edge")],
        };
        assert_eq!(
            gateway.routes,
            BTreeMap::from([("example.org".to_owned(), route)])
        );
        assert_eq!(&gateway.hosts, declaration.topology().hosts());
        assert_eq!(process(&declaration, host("dev-5")).gateway, None);
        let rendered = Configuration::host(&declaration, host("edge"), stated(host("edge")));
        let rendered: toml::Table = rendered.to_string().parse().expect("a document");
        let hosts = &rendered["process"]["gateway"]["routes"]["example.org"]["hosts"];
        assert_eq!(hosts.as_array().map(Vec::len), Some(2), "{rendered}");
        let rendered = Configuration::host(&declaration, host("dev-5"), stated(host("dev-5")));
        let rendered: toml::Table = rendered.to_string().parse().expect("a document");
        let apps: toml::Table = "[site]\ndomain = \"example.org\"\n\n[idle]\n"
            .parse()
            .expect("a table");
        assert_eq!(rendered["apps"], toml::Value::Table(apps), "{rendered}");
    }

    // A store host running in the project of `[locket] bucket` renders the bucket of that project
    // and the locket as its own; a cloud host that holds no store and a store host that is no
    // cloud host render none, and with no `bucket` stated no host renders one.
    #[test]
    fn a_store_host_in_the_buckets_project_renders_it() {
        let declaration = tempfile::tempdir().expect("a directory");
        copy(&fixture(), declaration.path());
        let accounts = declaration.path().join("accounts/google-cloud");
        fs::create_dir_all(&accounts).expect("the provider");
        fs::write(accounts.join("acme-infra.toml"), "number = 123456789012\n")
            .expect("the project");
        let file = declaration.path().join("chain/dev.toml");
        let manifest = fs::read_to_string(&file).expect("the locket's file");
        let cloud = "system = { project = \"acme-infra\", zone = \"us-central1-a\", \
                     machine-type = \"c4a-standard-1\", disk = \"20GiB\" }\n";
        let manifest = manifest.replacen(
            "store   = [\"dev-3\", \"local-server\"]",
            "store   = [\"dev-3\", \"local-server\", \"vault\"]",
            1,
        ) + &format!("\n[hosts.vault]\n{cloud}\n[hosts.edge]\n{cloud}");
        let buckets = |manifest: &str| {
            fs::write(&file, manifest).expect("the file");
            let declaration = Locket::open(&file, &known_root()).expect("the edited fixture");
            ["vault", "edge", "dev-3"].map(|name| {
                let host = declaration
                    .host(&name.parse().expect("a name"))
                    .expect("a host");
                process(&declaration, host).bucket.map(String::from)
            })
        };
        assert_eq!(buckets(&manifest), [None, None, None]);
        let stated = manifest.replacen(
            "[locket]\n",
            "[locket]\nbucket = { project = \"acme-infra\" }\n",
            1,
        );
        assert_eq!(
            buckets(&stated),
            [Some(String::from("gs://acme-infra-dev")), None, None]
        );
    }

    // A guest with nested virtualization renders it among its hypervisor's guests; one without
    // renders no key, as the fixture's renderings hold.
    #[test]
    fn a_guest_with_nested_virtualization_renders_it_on_its_hypervisor() {
        let declaration = tempfile::tempdir().expect("a directory");
        copy(&fixture(), declaration.path());
        let file = declaration.path().join("chain/dev.toml");
        let manifest = fs::read_to_string(&file).expect("the locket's file");
        let shares = "shares = [\"code\", \".config/locket\"] }";
        assert!(
            manifest.contains(shares),
            "the locket's file states `{shares}`"
        );
        let nested = manifest.replacen(
            shares,
            "shares = [\"code\", \".config/locket\"], nested-virtualization = true }",
            1,
        );
        fs::write(&file, nested).expect("the file");
        let declaration = Locket::open(&file, &known_root()).expect("the edited fixture");
        let laptop = declaration
            .host(&"laptop".parse().expect("a name"))
            .expect("the host");
        let rendered = Configuration::host(&declaration, laptop, stated(laptop));
        let rendered: toml::Table = rendered.to_string().parse().expect("a document");
        assert_eq!(
            rendered["guests"][0]["nested-virtualization"],
            toml::Value::Boolean(true)
        );
    }
}
