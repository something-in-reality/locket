//! A host: what the cluster's file declares of it (the [`Machine`] that runs it, the modules it
//! lists, its users), its [`Class`], and [`Host`], what it resolves to.

use bytesize::ByteSize;
use identity::{Name, UserName};
use nix::Platform;
use protocol::process::File;
use provision::google_cloud::{Port, Zone};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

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

/// A host as `[hosts.<name>]` declares it: `system`, the [`Machine`] that runs it, and the optional
/// `state-version`, `modules`, `users` and `ports`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Declared {
    /// The machine that runs it.
    #[serde(rename = "system")]
    pub(crate) machine: Machine,
    /// The release of its module system it was first installed with, when stated.
    pub(crate) state_version: Option<StateVersion>,
    /// The modules of `modules/` it lists, those every host takes first.
    #[serde(default)]
    pub(crate) modules: Vec<ModuleName>,
    /// The users it carries, those every host carries first.
    #[serde(default)]
    pub(crate) users: Vec<UserName>,
    /// What it serves to the internet.
    #[serde(default)]
    pub(crate) ports: Vec<Port>,
}

/// The machine that runs a host, as its `system` states it: a platform, as `"aarch64-darwin"`; a
/// guest's table, which has `hypervisor`; or a cloud host's table, which has `project`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Machine {
    /// A machine of its own, of the platform stated.
    Own(Platform),
    /// A virtual machine on a Mac the cluster declares, which runs the Mac's architecture on
    /// Linux.
    Guest(Guest),
    /// A Compute Engine instance, which runs its machine type's architecture on Linux.
    Cloud(Cloud),
}

impl<'de> Deserialize<'de> for Machine {
    /// Reads a string as a platform, a table with `hypervisor` as a [`Guest`], and a table with
    /// `project` as a [`Cloud`].
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = toml::Value::deserialize(deserializer)?;
        let machine = match &value {
            toml::Value::String(_) => Platform::deserialize(value).map(Machine::Own),
            toml::Value::Table(table) if table.contains_key("hypervisor") => {
                Guest::deserialize(value).map(Machine::Guest)
            }
            toml::Value::Table(table) if table.contains_key("project") => {
                Cloud::deserialize(value).map(Machine::Cloud)
            }
            _ => {
                return Err(D::Error::custom(
                    "expected a platform such as `aarch64-linux`, a guest's table with \
                     `hypervisor`, or a cloud host's table with `project`",
                ));
            }
        };
        machine.map_err(D::Error::custom)
    }
}

/// A Compute Engine machine type: lower-case letters, digits and `-`, as `c4a-standard-4`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct MachineType(String);

impl TryFrom<String> for MachineType {
    type Error = Error;

    fn try_from(text: String) -> Result<Self, Error> {
        let valid = !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if valid {
            Ok(MachineType(text))
        } else {
            Err(Error::value(
                "a machine type: lower-case letters, digits and `-`, as `c4a-standard-4`",
                text,
            ))
        }
    }
}

impl MachineType {
    /// Returns the platform the machine type runs: `aarch64-linux` when its series, the text
    /// before the first `-`, ends in `a` (as `c4a`, `n4a`, `t2a`), and `x86_64-linux` otherwise.
    pub(crate) fn platform(&self) -> Platform {
        let series = self.0.split('-').next().unwrap_or_default();
        if series.ends_with('a') {
            Platform::Aarch64Linux
        } else {
            Platform::X86_64Linux
        }
    }
}

/// A GiB, the unit Compute Engine sizes a disk in.
const GIB: u64 = 1 << 30;

/// Reads a size that is a whole number of GiB, as that number.
fn whole_gib<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let size = ByteSize::deserialize(deserializer)?;
    if size.as_u64() % GIB == 0 {
        Ok(size.as_u64() / GIB)
    } else {
        Err(D::Error::custom(Error::value(
            "a disk of a cloud host: a whole number of GiB",
            size.to_string(),
        )))
    }
}

/// A cloud host's instance, as its `system` table states it: the Google Cloud `project` and
/// `zone` it is in, its `machine-type`, and the size of its boot `disk`, a whole number of GiB.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Cloud {
    pub(crate) project: String,
    pub(crate) zone: Zone,
    pub(crate) machine_type: MachineType,
    #[serde(deserialize_with = "whole_gib")]
    pub(crate) disk: u64,
}

impl Cloud {
    /// Returns the project: an account of `services/google-cloud/`.
    #[must_use]
    pub(crate) fn project(&self) -> &str {
        &self.project
    }

    /// Returns the zone.
    #[must_use]
    pub(crate) fn zone(&self) -> &Zone {
        &self.zone
    }

    /// Returns the machine type, as `c4a-standard-4`.
    #[must_use]
    pub(crate) fn machine_type(&self) -> &str {
        &self.machine_type.0
    }

    /// Returns the size of the boot disk, in GiB.
    #[must_use]
    pub(crate) fn disk(&self) -> u64 {
        self.disk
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

/// A guest, as its `system` table states it: a NixOS host that runs as a virtual machine on a Mac
/// the cluster declares, its `hypervisor`, with the `memory` and the `disk` it is given and every
/// core of the Mac, the folders it shares with the Mac, its optional `shares`, each a path
/// relative to home, and its optional `nested-virtualization` and `sound`, each false unless
/// stated.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Guest {
    pub(crate) hypervisor: Name,
    pub(crate) memory: ByteSize,
    pub(crate) disk: ByteSize,
    #[serde(default)]
    pub(crate) shares: Vec<Share>,
    #[serde(default)]
    pub(crate) nested_virtualization: bool,
    #[serde(default)]
    pub(crate) sound: bool,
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

    /// Returns whether the guest runs with nested virtualization: it has `/dev/kvm`, and its
    /// hypervisor never saves its memory at stop, so it cold-boots at each start.
    #[must_use]
    pub fn nested_virtualization(&self) -> bool {
        self.nested_virtualization
    }

    /// Returns whether the guest has the Mac's speakers and microphone.
    #[must_use]
    pub fn sound(&self) -> bool {
        self.sound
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

/// A host the declaration composes, of either class, resolved: its name, the [`Machine`] that runs
/// it, the platform it builds for, what its imports compose, and its users. The topology names each host by its id and holds the roles a NixOS host holds. A darwin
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
    pub(crate) machine: Machine,
    pub(crate) ports: Vec<Port>,
}

impl Host {
    /// Returns the host's name, its `networking.hostName`.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the platform the host builds for: the platform its `system` states, for a guest
    /// its hypervisor's architecture on Linux, and for a cloud host its machine type's.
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
    /// `[hosts.<name>] state-version` states, else `[defaults]`'s for its class, or `None` when the
    /// declaration states none.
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

    /// Returns the machine that runs the host, which its `system` states.
    #[must_use]
    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    /// Returns what the host serves to the internet, which its firewall admits.
    #[must_use]
    pub fn ports(&self) -> &[Port] {
        &self.ports
    }
}
