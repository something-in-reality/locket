//! A host: what `cluster.toml` declares of it (its platform, the programs and settings it
//! imports, its users, the machine that runs it), its [`Class`], and [`Host`], what it resolves to.

use std::collections::BTreeSet;

use bytesize::ByteSize;
use identity::{Name, UserName};
use nix::Platform;
use protocol::process::File;
use serde::Deserialize;

use crate::error::Error;
use crate::tree::{Root, RootName};

/// The class of a host, as the module system names the modules its system evaluates, which the
/// kernel of its platform decides. The class decides how its system is composed and activated,
/// where a managed file lands and whom it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// A NixOS host, on a Linux platform.
    Nixos,
    /// A darwin host, on a Darwin platform, composed through nix-darwin.
    Darwin,
}

impl From<Platform> for Class {
    /// Returns the class of a host on `platform`.
    fn from(platform: Platform) -> Self {
        if platform.is_darwin() {
            Class::Darwin
        } else {
            Class::Nixos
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
}

/// A host as `[hosts.<name>]` declares it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Fields")]
pub(crate) struct Declared {
    /// The platform it states; a guest states none and takes its hypervisor's architecture.
    pub(crate) system: Option<Platform>,
    pub(crate) programs: Vec<RootName>,
    pub(crate) settings: Vec<RootName>,
    pub(crate) users: Vec<UserName>,
    /// The machine a provider runs for the host, a NixOS host's alone.
    pub(crate) instance: Option<provision::Instance>,
    /// The machine of the cluster the host runs on as a guest.
    pub(crate) guest: Option<Guest>,
}

/// A host's table as written, before its guest's keys are read together.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fields {
    system: Option<Platform>,
    #[serde(default)]
    programs: Vec<RootName>,
    #[serde(default)]
    settings: Vec<RootName>,
    #[serde(default)]
    users: Vec<UserName>,
    instance: Option<provision::Instance>,
    hypervisor: Option<Name>,
    memory: Option<ByteSize>,
    disk: Option<ByteSize>,
    shares: Option<Vec<Share>>,
}

impl TryFrom<Fields> for Declared {
    type Error = Error;

    /// Reads `hypervisor`, `memory` and `disk` as one guest, which states all three or none, with
    /// its `shares`; a guest states no `system`, and every other host states one.
    fn try_from(fields: Fields) -> Result<Self, Error> {
        let guest = match (fields.hypervisor, fields.memory, fields.disk) {
            (Some(hypervisor), Some(memory), Some(disk)) => Some(Guest {
                hypervisor,
                memory,
                disk,
                shares: fields.shares.unwrap_or_default(),
            }),
            (None, None, None) if fields.shares.is_some() => {
                return Err(Error::declared(
                    "expected `shares` on a guest alone, beside its `hypervisor`, found it on a \
                     host of its own machine",
                ));
            }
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
        match (&guest, fields.system) {
            (Some(_), Some(system)) => {
                return Err(Error::declared(format!(
                    "expected no `system` on a guest, which runs its hypervisor's architecture \
                     on Linux, found `{system}`"
                )));
            }
            (None, None) => {
                return Err(Error::declared(
                    "expected `system`, the host's platform, on a host of its own machine, found \
                     none",
                ));
            }
            _ => {}
        }
        Ok(Declared {
            system: fields.system,
            programs: fields.programs,
            settings: fields.settings,
            users: fields.users,
            instance: fields.instance,
            guest,
        })
    }
}

/// A folder of a home a guest shares from its hypervisor: a relative path of plain components,
/// as `code` or `notes/work`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Share(String);

impl Share {
    /// Returns the folder's path below a home.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Share {
    type Error = Error;

    fn try_from(text: String) -> Result<Self, Error> {
        let plain = !text.is_empty()
            && text
                .split('/')
                .all(|component| !matches!(component, "" | "." | ".."));
        if plain {
            Ok(Share(text))
        } else {
            Err(Error::value(
                "a folder below a home: a relative path of plain components",
                text,
            ))
        }
    }
}

/// A guest: a NixOS host that runs as a virtual machine on another host of the cluster, its
/// hypervisor, with the memory and the disk it is given, every core of the hypervisor, and the
/// folders of its hypervisor's users' homes it shares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guest {
    pub(crate) hypervisor: Name,
    pub(crate) memory: ByteSize,
    pub(crate) disk: ByteSize,
    pub(crate) shares: Vec<Share>,
}

impl Guest {
    /// Returns the host the guest runs on.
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

    /// Returns the folders of each of its hypervisor's users' homes the guest shares, each a path
    /// below the home, which the guest mounts at its path on the hypervisor.
    pub fn shares(&self) -> impl Iterator<Item = &str> {
        self.shares.iter().map(Share::as_str)
    }
}

/// One directory a host imports: the root that holds it, its name, and the users that carry its
/// `home/` files. A `users/` import is carried by its own user, every other by every user the
/// host declares.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Import<'a> {
    pub(crate) root: Root,
    pub(crate) name: &'a str,
    pub(crate) carriers: &'a [UserName],
}

impl Declared {
    /// Returns every import, with its root and its carriers, in the order its files apply: its
    /// programs, its settings, then its users.
    pub(crate) fn imports(&self) -> impl Iterator<Item = Import<'_>> {
        let users = self.users.iter().map(|user| Import {
            root: Root::Users,
            name: user.as_str(),
            carriers: std::slice::from_ref(user),
        });
        carried(Root::Programs, &self.programs, &self.users)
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

/// A host the declaration composes, of either class, resolved: its name, what it builds for, and
/// under emulation, what its imports compose, its users, and the hypervisor it runs on as a
/// guest. A NixOS host is a host of the cluster: the topology names it by its id and holds the
/// roles it holds. A darwin host is a Mac whose system belmont composes and activates, and is in
/// no topology.
///
/// [`Declaration::hosts`](crate::Declaration::hosts) returns every host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub(crate) name: Name,
    pub(crate) platform: Platform,
    pub(crate) emulated_systems: BTreeSet<Platform>,
    pub(crate) modules: Vec<String>,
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

    /// Returns the platform the host builds for: its `system`, or for a guest its hypervisor's
    /// architecture on Linux.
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

    /// Returns the `.nix` fragments its imports hold, infra-relative, in import order.
    #[must_use]
    pub fn modules(&self) -> &[String] {
        &self.modules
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
