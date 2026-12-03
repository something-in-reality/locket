//! A host as declared, its [`Class`] and [`Machine`], and [`Host`], what it resolves to.

use bytesize::ByteSize;
use identity::{Name, UserName};
use nix::Platform;
use protocol::process::{File, RekeyedSecret};
use provision::google_cloud::Zone;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::Error;
use crate::secret::Readable;
use crate::tree::{Import, ModuleName};

/// A host's `system.stateVersion`, as its class's module system types it: a NixOS release,
/// `"26.11"`, or a nix-darwin state version, `6`.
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

/// A host's class, as the module system names it, decided by its platform's kernel.
///
/// The class decides how the host's system is composed and activated.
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
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Declared {
    /// The machine that runs it, as stated: a cloud host's project when it states one.
    #[serde(rename = "system")]
    pub(crate) machine: Machine<Option<String>>,
    /// A short line on what the host is for, when stated.
    pub(crate) description: Option<Description>,
    /// Its `system.stateVersion`, if stated.
    pub(crate) state_version: Option<StateVersion>,
    /// The modules of `modules/` it lists, those every host takes first.
    #[serde(default)]
    pub(crate) modules: Vec<ModuleName>,
    /// The users it carries, those every host carries first.
    #[serde(default)]
    pub(crate) users: Vec<UserName>,
}

/// The machine that runs a host, as its `system` states it, with a cloud host's `Project`: its
/// project, or as stated, `Option<String>`, before the locket's file gives it its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Machine<Project = String> {
    /// A machine of its own, of the platform stated, as `"aarch64-darwin"`.
    Own(Platform),
    /// A virtual machine on a Mac the locket declares: a table with `hypervisor`.
    Guest(Guest),
    /// A Compute Engine instance: a table with `zone`.
    Cloud(Cloud<Project>),
}

impl Machine<Option<String>> {
    /// Returns the machine with a cloud host's project its own or else `project`, or `None` for a
    /// cloud host that states none when `project` is `None`.
    pub(crate) fn placed(self, project: Option<&str>) -> Option<Machine> {
        Some(match self {
            Machine::Own(platform) => Machine::Own(platform),
            Machine::Guest(guest) => Machine::Guest(guest),
            Machine::Cloud(cloud) => Machine::Cloud(Cloud {
                project: cloud.project.or_else(|| project.map(str::to_owned))?,
                zone: cloud.zone,
                machine_type: cloud.machine_type,
                disk: cloud.disk,
            }),
        })
    }
}

impl<'de> Deserialize<'de> for Machine<Option<String>> {
    /// Reads a string as a platform, and a table as a [`Guest`] or a [`Cloud`] by its key.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = toml::Value::deserialize(deserializer)?;
        let machine = match &value {
            toml::Value::String(_) => Platform::deserialize(value).map(Machine::Own),
            toml::Value::Table(table) if table.contains_key("hypervisor") => {
                Guest::deserialize(value).map(Machine::Guest)
            }
            toml::Value::Table(table) if table.contains_key("zone") => {
                Cloud::deserialize(value).map(Machine::Cloud)
            }
            _ => {
                return Err(D::Error::custom(
                    "expected a platform such as `aarch64-linux`, a guest's table with \
                     `hypervisor`, or a cloud host's table with `zone`",
                ));
            }
        };
        machine.map_err(D::Error::custom)
    }
}

impl<Project> std::fmt::Display for Machine<Project> {
    /// Writes where the machine runs: `macOS` for a Mac, the Mac's name for a guest, `GCP` for a
    /// Compute Engine instance, and the platform of a machine of its own.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Machine::Own(platform) if platform.is_darwin() => f.write_str("macOS"),
            Machine::Own(platform) => platform.fmt(f),
            Machine::Guest(guest) => guest.hypervisor.fmt(f),
            Machine::Cloud(_) => f.write_str("GCP"),
        }
    }
}

/// A host's description: one line of text, trimmed and not empty.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Description(String);

impl TryFrom<String> for Description {
    type Error = Error;

    fn try_from(text: String) -> Result<Self, Error> {
        let text = text.trim();
        if text.is_empty() || text.contains('\n') {
            Err(Error::value("a description: one non-empty line", text))
        } else {
            Ok(Description(text.to_owned()))
        }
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
    /// Returns the platform the machine type runs: `aarch64-linux` if its series, the text before
    /// the first `-`, ends in `a` (as `c4a`), else `x86_64-linux`.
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

/// A cloud host's Compute Engine instance, as its `system` table states it: `project`, `zone`,
/// `machine-type`, and the boot `disk` in whole GiB. The project is `[defaults] project` where the
/// table states none ([`Machine`]'s `Project`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Cloud<Project = String> {
    pub(crate) project: Project,
    pub(crate) zone: Zone,
    pub(crate) machine_type: MachineType,
    #[serde(deserialize_with = "whole_gib")]
    pub(crate) disk: u64,
}

impl Cloud {
    /// Returns the project: an account of `accounts/google-cloud/`, its own or
    /// `[defaults] project`.
    #[must_use]
    pub(crate) fn project(&self) -> &str {
        &self.project
    }
}

impl<Project> Cloud<Project> {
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

/// A folder of a home a guest shares from its hypervisor, a relative path such as `notes/work`.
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

/// A guest, as its `system` table states it: a NixOS virtual machine on the Mac `hypervisor`,
/// given `memory`, `disk` and every core of the Mac.
///
/// `shares`, `nested-virtualization`, `sound` and `displays` are optional, each empty, false or
/// 0 unless stated.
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
    #[serde(default)]
    pub(crate) displays: u32,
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

    /// Returns the folders the guest shares with its hypervisor, each mounted at the same path
    /// below its user's home.
    pub fn shares(&self) -> impl Iterator<Item = &str> {
        self.shares.iter().map(Share::as_str)
    }

    /// Returns whether the guest runs with nested virtualization.
    ///
    /// Such a guest has `/dev/kvm`, and its hypervisor never saves its memory at stop, so it
    /// cold-boots at each start.
    #[must_use]
    pub fn nested_virtualization(&self) -> bool {
        self.nested_virtualization
    }

    /// Returns whether the guest has the Mac's speakers and microphone.
    #[must_use]
    pub fn sound(&self) -> bool {
        self.sound
    }

    /// Returns the guest's displays, each a window covering one of the Mac's screens; 0, headless.
    ///
    /// The hypervisor never saves a guest with a display at stop: it powers it off, and the guest
    /// boots at each start.
    #[must_use]
    pub fn displays(&self) -> u32 {
        self.displays
    }
}

impl Declared {
    /// Returns the machine that runs the host, as stated.
    #[must_use]
    pub fn machine(&self) -> &Machine<Option<String>> {
        &self.machine
    }

    /// Returns the host's `description`, when it states one.
    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description
            .as_ref()
            .map(|description| description.0.as_str())
    }

    /// Returns every directory the host imports, in the order its files apply: its modules, then
    /// its users.
    pub(crate) fn imports(&self) -> impl Iterator<Item = Import<'_>> {
        self.modules
            .iter()
            .map(Import::Module)
            .chain(self.users.iter().map(Import::User))
    }
}

/// A host the declaration composes, of either class, resolved.
///
/// A darwin host is a Mac, whose system locket composes and the Mac builds and activates itself.
/// [`Locket::hosts`](crate::Locket::hosts) returns every host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub(crate) name: Name,
    pub(crate) platform: Platform,
    pub(crate) modules: Vec<String>,
    pub(crate) users: Vec<UserName>,
    pub(crate) files: Vec<File>,
    pub(crate) secrets: Readable<RekeyedSecret>,
    pub(crate) state_version: Option<StateVersion>,
    pub(crate) machine: Machine,
}

impl Host {
    /// Returns the host's name, its `networking.hostName`.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the platform the host builds for: its `system`'s, for a guest its hypervisor's
    /// architecture on Linux, for a cloud host its machine type's.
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

    /// Returns the host's `system.stateVersion`: its `state-version`, else `[defaults]`'s for its
    /// class, or `None` if neither is stated.
    #[must_use]
    pub fn state_version(&self) -> Option<&StateVersion> {
        self.state_version.as_ref()
    }

    /// Returns the managed files its imports hold, in import order.
    #[must_use]
    pub fn files(&self) -> &[File] {
        &self.files
    }

    /// Returns every secret the host may read, each rekeyed for it; its configuration names
    /// those it reads.
    #[must_use]
    pub fn secrets(&self) -> &Readable<RekeyedSecret> {
        &self.secrets
    }

    /// Returns the machine that runs the host.
    #[must_use]
    pub fn machine(&self) -> &Machine {
        &self.machine
    }
}
