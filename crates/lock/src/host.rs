//! A host: what `cluster.toml` declares of it (its architecture, what it imports from the three
//! roots, the machine that runs it), its [`Class`], and [`Host`], what it resolves to with what
//! `cluster.lock` records.

use std::collections::{BTreeMap, BTreeSet};

use bytesize::ByteSize;
use identity::{Id, Name, UserName};
use nix::Platform;
use protocol::process::File;
use serde::Deserialize;

use crate::error::Error;
use crate::resolution::{InputName, Pin};
use crate::tree::{Root, RootName};

/// The superuser: the owner of a managed file at an absolute path.
pub(crate) const ROOT: &str = "root";

/// A machine architecture a host declares; the host's class supplies the OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Architecture {
    /// 64-bit x86.
    X86_64,
    /// 64-bit ARM.
    Aarch64,
}

impl Architecture {
    /// Returns the platform a host of `class` on this architecture builds for.
    pub(crate) fn platform(self, class: Class) -> Platform {
        match (class, self) {
            (Class::Nixos, Architecture::X86_64) => Platform::X86_64Linux,
            (Class::Nixos, Architecture::Aarch64) => Platform::Aarch64Linux,
            (Class::Darwin, Architecture::X86_64) => Platform::X86_64Darwin,
            (Class::Darwin, Architecture::Aarch64) => Platform::Aarch64Darwin,
        }
    }
}

/// The class of a host, as the module system names the modules its system evaluates: the table
/// of `cluster.toml` that declares it, and the kernel of its platform. The class decides how its
/// system is composed and activated, where a managed file lands and whom it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// A NixOS host, of `[nixos.hosts]`, on a Linux platform.
    Nixos,
    /// A darwin host, of `[darwin.hosts]`, on a Darwin platform, composed through nix-darwin.
    Darwin,
}

impl From<Platform> for Class {
    /// Returns the class of a host on `platform`.
    fn from(platform: Platform) -> Self {
        match platform {
            Platform::X86_64Linux | Platform::Aarch64Linux => Class::Nixos,
            Platform::X86_64Darwin | Platform::Aarch64Darwin => Class::Darwin,
        }
    }
}

impl Class {
    /// Returns the directory that holds the users' homes.
    pub(crate) fn homes(self) -> &'static str {
        match self {
            Class::Nixos => "/home",
            Class::Darwin => "/Users",
        }
    }

    /// Returns the group a user's files belong to.
    pub(crate) fn users(self) -> &'static str {
        match self {
            Class::Nixos => "users",
            Class::Darwin => "staff",
        }
    }

    /// Returns the group the superuser's files belong to.
    pub(crate) fn root(self) -> &'static str {
        match self {
            Class::Nixos => ROOT,
            Class::Darwin => "wheel",
        }
    }
}

/// A host as `[nixos.hosts]` or `[darwin.hosts]` declares it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Fields")]
pub(crate) struct Declared {
    pub(crate) architecture: Architecture,
    pub(crate) features: Vec<RootName>,
    pub(crate) settings: Vec<RootName>,
    pub(crate) users: Vec<UserName>,
    /// The machine a provider runs for the host, a NixOS host's alone.
    pub(crate) instance: Option<provision::Instance>,
    /// The machine of the cluster the host runs on as a guest, a NixOS host's alone.
    pub(crate) guest: Option<Guest>,
}

/// A host's table as written, before its guest's keys are read together.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    architecture: Architecture,
    #[serde(default)]
    features: Vec<RootName>,
    #[serde(default)]
    settings: Vec<RootName>,
    #[serde(default)]
    users: Vec<UserName>,
    instance: Option<provision::Instance>,
    hypervisor: Option<Name>,
    memory: Option<ByteSize>,
    disk: Option<ByteSize>,
}

impl TryFrom<Fields> for Declared {
    type Error = Error;

    /// Reads `hypervisor`, `memory` and `disk` as one guest, which states all three or none.
    fn try_from(fields: Fields) -> Result<Self, Error> {
        let guest = match (fields.hypervisor, fields.memory, fields.disk) {
            (Some(hypervisor), Some(memory), Some(disk)) => Some(Guest {
                hypervisor,
                memory,
                disk,
            }),
            (None, None, None) => None,
            (hypervisor, memory, disk) => {
                let stated = [
                    ("hypervisor", hypervisor.is_some()),
                    ("memory", memory.is_some()),
                    ("disk", disk.is_some()),
                ];
                let stated: Vec<_> = stated
                    .iter()
                    .filter(|(_, stated)| *stated)
                    .map(|(key, _)| format!("`{key}`"))
                    .collect();
                return Err(Error::declared(format!(
                    "expected `hypervisor`, `memory` and `disk` together, found {} alone",
                    stated.join(" and ")
                )));
            }
        };
        Ok(Declared {
            architecture: fields.architecture,
            features: fields.features,
            settings: fields.settings,
            users: fields.users,
            instance: fields.instance,
            guest,
        })
    }
}

/// A guest: a NixOS host that runs as a virtual machine on another host of the cluster, its
/// hypervisor, with the memory and the disk it is given and every core of the hypervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guest {
    pub(crate) hypervisor: Name,
    pub(crate) memory: ByteSize,
    pub(crate) disk: ByteSize,
}

impl Guest {
    /// Returns the host the guest runs on. Public for `tests/lock.rs`, which holds a guest to
    /// the hypervisor it declares.
    #[must_use]
    pub fn hypervisor(&self) -> &Name {
        &self.hypervisor
    }

    /// Returns the memory the guest is given, in bytes.
    #[must_use]
    pub fn memory(&self) -> u64 {
        self.memory.as_u64()
    }

    /// Returns the size of the guest's disk, in bytes.
    #[must_use]
    pub fn disk(&self) -> u64 {
        self.disk.as_u64()
    }
}

/// One directory a host imports: the root that names it, its name, and the users that carry its
/// `home/` files. A `users/` import is carried by its own user, every other by every user
/// the host declares.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Import<'a> {
    pub(crate) root: Root,
    pub(crate) name: &'a str,
    pub(crate) carriers: &'a [UserName],
}

impl Declared {
    /// Returns every import, with its root and its carriers, in the order its files apply.
    pub(crate) fn imports(&self) -> impl Iterator<Item = Import<'_>> {
        let users = self.users.iter().map(|user| Import {
            root: Root::Users,
            name: user.as_str(),
            carriers: std::slice::from_ref(user),
        });
        carried(Root::Features, &self.features, &self.users)
            .chain(carried(Root::Settings, &self.settings, &self.users))
            .chain(users)
    }
}

/// Returns each of `names` under `root` as an import `carriers` carry.
fn carried<'a>(
    root: Root,
    names: &'a [RootName],
    carriers: &'a [UserName],
) -> impl Iterator<Item = Import<'a>> {
    names.iter().map(move |name| Import {
        root,
        name: name.as_str(),
        carriers,
    })
}

/// A host of the cluster, of either class, resolved: its name and id, what it builds for, and
/// under emulation, what its imports compose, the inputs they state, its users, and the
/// hypervisor it runs on as a guest. The roles it holds are the topology's.
///
/// [`Declaration::hosts`](crate::Declaration::hosts) returns every host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub(crate) name: Name,
    pub(crate) id: Id<identity::Host>,
    pub(crate) platform: Platform,
    pub(crate) emulated_systems: BTreeSet<Platform>,
    pub(crate) inputs: BTreeMap<InputName, Pin>,
    pub(crate) modules: Vec<String>,
    pub(crate) packages: BTreeSet<String>,
    pub(crate) users: Vec<UserName>,
    pub(crate) files: Vec<File>,
    pub(crate) guest: Option<Guest>,
}

impl Host {
    /// Returns the host's name, its `networking.hostName`.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the host's id.
    #[must_use]
    pub fn id(&self) -> Id<identity::Host> {
        self.id
    }

    /// Returns the platform the host builds for.
    #[must_use]
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// Returns the host's class, which its platform decides.
    #[must_use]
    pub fn class(&self) -> Class {
        Class::from(self.platform)
    }

    /// Returns the platforms the host builds for under emulation, as a builder: those of the
    /// hosts assigned to it other than its own, NixOS's `boot.binfmt.emulatedSystems`.
    #[must_use]
    pub fn emulated_systems(&self) -> &BTreeSet<Platform> {
        &self.emulated_systems
    }

    /// Returns the inputs its fragments state, each pinned, which its modules read as
    /// `inputs.<name>`.
    #[must_use]
    pub fn inputs(&self) -> &BTreeMap<InputName, Pin> {
        &self.inputs
    }

    /// Returns the `.nix` fragments its imports hold, infra-relative, in import order.
    #[must_use]
    pub fn modules(&self) -> &[String] {
        &self.modules
    }

    /// Returns the packages its `features/` imports name, each an attribute of nixpkgs.
    #[must_use]
    pub fn packages(&self) -> &BTreeSet<String> {
        &self.packages
    }

    /// Returns the users it carries, in the order the host declares them.
    #[must_use]
    pub fn users(&self) -> &[UserName] {
        &self.users
    }

    /// Returns the managed files its imports hold, in import order, each secret rekeyed under
    /// the host's seed.
    #[must_use]
    pub fn files(&self) -> &[File] {
        &self.files
    }

    /// Returns the hypervisor the host runs on, with its memory and disk, when it is a guest.
    #[must_use]
    pub fn guest(&self) -> Option<&Guest> {
        self.guest.as_ref()
    }
}
