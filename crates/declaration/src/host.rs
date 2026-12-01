//! A host: what the cluster's file declares of it (its platform, the modules it lists, its
//! users, the machine that runs it), its [`Class`], and [`Host`], what it resolves to.

use bytesize::ByteSize;
use identity::{Name, UserName};
use nix::Platform;
use protocol::process::File;
use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::tree::{Import, ModuleName};

/// A host's `system.stateVersion`: the release of its class's module system it was first
/// installed with, as that module system types it. A NixOS host's is nixpkgs' release, `"26.11"`;
/// a darwin host's is nix-darwin's state version, `6`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StateVersion {
    /// A release, as NixOS states it.
    Release(String),
    /// A number, as nix-darwin states it.
    Number(u32),
}

impl std::fmt::Display for StateVersion {
    /// Writes the version as TOML spells it: a release quoted, a number bare.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StateVersion::Release(release) => write!(f, "\"{release}\""),
            StateVersion::Number(number) => write!(f, "{number}"),
        }
    }
}

/// The class of a host, as the module system names the modules its system evaluates, which the
/// kernel of its platform decides. The class decides how its system is composed and activated.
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
    /// Returns the class's name, as the module system spells it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Nixos => "nixos",
            Class::Darwin => "darwin",
        }
    }
}

/// A host as `[hosts.<name>]` declares it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Fields")]
pub(crate) struct Declared {
    /// The modules of `modules/` it lists, those every host takes first.
    pub(crate) modules: Vec<ModuleName>,
    /// The users it carries, those every host carries first.
    pub(crate) users: Vec<UserName>,
    /// The release of its module system it was first installed with, when stated.
    pub(crate) state_version: Option<StateVersion>,
    /// The machine that runs it.
    pub(crate) machine: Machine,
}

/// The machine that runs a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Machine {
    /// A machine of its own, of the platform it states.
    Own { system: Platform },
    /// A virtual machine on another host the cluster declares, which runs that host's
    /// architecture on Linux.
    Guest(Guest),
}

impl Machine {
    /// Returns the guest, when the machine is one.
    pub(crate) fn guest(&self) -> Option<&Guest> {
        match self {
            Machine::Own { .. } => None,
            Machine::Guest(guest) => Some(guest),
        }
    }
}

/// A host's table as written, before its guest's keys are read together.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Fields {
    system: Option<Platform>,
    state_version: Option<StateVersion>,
    #[serde(default)]
    modules: Vec<ModuleName>,
    #[serde(default)]
    users: Vec<UserName>,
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
                    "`shares` not permitted without `hypervisor`",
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
                    "incomplete guest: only {} stated",
                    stated.join(" and ")
                )));
            }
        };
        let machine = match (guest, fields.system) {
            (Some(_), Some(system)) => {
                return Err(Error::declared(format!(
                    "`system` not permitted on a guest: `{system}`"
                )));
            }
            (Some(guest), None) => Machine::Guest(guest),
            (None, Some(system)) => Machine::Own { system },
            (None, None) => {
                return Err(Error::declared("missing `system`"));
            }
        };
        Ok(Declared {
            modules: fields.modules,
            users: fields.users,
            state_version: fields.state_version,
            machine,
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

/// A guest: a NixOS host that runs as a virtual machine on another host the cluster declares, its
/// hypervisor, with the memory and the disk it is given, every core of the hypervisor, and the
/// folders, each a path relative to home, it shares with the hypervisor.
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

    /// Returns the folders the guest shares with its hypervisor, each a path relative to home,
    /// which the guest mounts at the same path relative to its user's home.
    pub fn shares(&self) -> impl Iterator<Item = &str> {
        self.shares.iter().map(Share::as_str)
    }
}

impl Declared {
    /// Returns every directory the host imports, in the order its files apply: the modules it
    /// lists, then its users.
    pub(crate) fn imports(&self) -> impl Iterator<Item = Import<'_>> {
        self.modules
            .iter()
            .map(Import::Module)
            .chain(self.users.iter().map(Import::User))
    }
}

/// A host the declaration composes, of either class, resolved: its name, what it builds for,
/// what its imports compose, its users, and the hypervisor it runs on as a
/// guest. The topology names each host by its id and holds the roles a NixOS host holds. A darwin
/// host is a Mac, whose system belmont composes and the Mac builds and activates itself; it holds
/// no role.
///
/// [`Declaration::hosts`](crate::Declaration::hosts) returns every host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub(crate) name: Name,
    pub(crate) platform: Platform,
    pub(crate) modules: Vec<String>,
    pub(crate) users: Vec<UserName>,
    pub(crate) files: Vec<File>,
    pub(crate) state_version: Option<StateVersion>,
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

    /// Returns the `.nix` files its imports hold, declaration-relative, in import order.
    #[must_use]
    pub fn modules(&self) -> &[String] {
        &self.modules
    }

    /// Returns the users it carries, in the order the host declares them.
    #[must_use]
    pub fn users(&self) -> &[UserName] {
        &self.users
    }

    /// Returns the release of its module system the host was first installed with, which
    /// `[hosts.<name>] state-version` states, or `None` when the declaration states none.
    #[must_use]
    pub fn state_version(&self) -> Option<&StateVersion> {
        self.state_version.as_ref()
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
