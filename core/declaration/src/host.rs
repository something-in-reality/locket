//! A host as `[hosts.<host>]` declares it, its [`Class`], and [`Host`], what it resolves to.

use std::fmt;

use identity::{Id, Name, UserName};
use nix::Platform;
use provider::Table;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::Error;
use crate::file::File;
use crate::secret::{Readable, RekeyedSecret};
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

impl fmt::Display for StateVersion {
    /// Writes the version as TOML spells it: a release quoted, a number bare.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StateVersion::Release(release) => write!(f, "\"{release}\""),
            StateVersion::Number(number) => write!(f, "{number}"),
        }
    }
}

/// A host's class, as the module system names it, decided by its platform's kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Class {
    /// A NixOS host, on a Linux platform.
    Nixos,
    /// A darwin host, on a Darwin platform, composed through nix-darwin.
    Darwin,
}

impl From<Platform> for Class {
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

impl fmt::Display for Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

/// A host as `[hosts.<host>]` declares it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Declared {
    /// Its platform.
    pub(crate) system: Platform,
    /// Where its driver makes it; absent for a machine that exists.
    pub(crate) machine: Option<Table>,
    /// A short line on what the host is for.
    pub(crate) description: Option<Description>,
    /// The modules of `modules/` it takes.
    #[serde(default)]
    pub(crate) modules: Vec<ModuleName>,
    /// The users it carries, each with an account.
    #[serde(default)]
    pub(crate) users: Vec<UserName>,
    /// `state-version`, refused: the locket states each class's.
    #[serde(
        default,
        rename = "state-version",
        deserialize_with = "refuse_state_version"
    )]
    state_version: (),
}

/// Refuses a host's `state-version`, naming where the locket states it.
fn refuse_state_version<'de, D: Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(D::Error::custom(
        "unsupported `state-version` of a host: the locket states each class's as \
         `[locket] state-version = { nixos = \"<release>\", darwin = <number> }`",
    ))
}

impl Declared {
    /// Returns the directories the host imports: its modules, then its users.
    pub(crate) fn imports(&self) -> impl Iterator<Item = Import<'_>> {
        let modules = self.modules.iter().map(Import::Module);
        modules.chain(self.users.iter().map(Import::User))
    }
}

/// A host's description: one line of text, trimmed and not empty.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Description(String);

impl Description {
    /// Returns the line.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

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

/// A host, resolved: what its system is composed from.
#[derive(Debug, Clone, PartialEq)]
pub struct Host {
    pub(crate) name: Name,
    pub(crate) id: Id<identity::Host>,
    pub(crate) system: Platform,
    pub(crate) machine: Option<Table>,
    pub(crate) description: Option<String>,
    pub(crate) modules: Vec<String>,
    pub(crate) users: Vec<UserName>,
    pub(crate) files: Vec<File>,
    pub(crate) secrets: Readable<RekeyedSecret>,
    pub(crate) state_version: Option<StateVersion>,
}

impl Host {
    /// Returns its name.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns its id, its seed's.
    #[must_use]
    pub fn id(&self) -> Id<identity::Host> {
        self.id
    }

    /// Returns its platform.
    #[must_use]
    pub fn system(&self) -> Platform {
        self.system
    }

    /// Returns its class, its platform's.
    #[must_use]
    pub fn class(&self) -> Class {
        Class::from(self.system)
    }

    /// Returns where its driver makes it, `None` for a machine that exists.
    #[must_use]
    pub fn machine(&self) -> Option<&Table> {
        self.machine.as_ref()
    }

    /// Returns its description.
    #[must_use]
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// Returns the declaration-relative paths of the parts it takes, in import order: each part
    /// of its modules, then each user's folder.
    #[must_use]
    pub fn modules(&self) -> &[String] {
        &self.modules
    }

    /// Returns the users it carries.
    #[must_use]
    pub fn users(&self) -> &[UserName] {
        &self.users
    }

    /// Returns the files it manages in its users' homes.
    #[must_use]
    pub fn files(&self) -> &[File] {
        &self.files
    }

    /// Returns every secret it may read, each rekeyed for it.
    #[must_use]
    pub fn secrets(&self) -> &Readable<RekeyedSecret> {
        &self.secrets
    }

    /// Returns its class's state version, as `[locket] state-version` states it.
    #[must_use]
    pub fn state_version(&self) -> Option<&StateVersion> {
        self.state_version.as_ref()
    }
}
