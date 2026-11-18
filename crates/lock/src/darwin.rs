//! A darwin host: a Mac `[darwin.hosts]` declares, with the keys a NixOS host declares, composed
//! through nix-darwin. It holds no role, no id and no seed, runs no belmont process, and is named
//! by no topology, so it is its own type, [`Host`], which no operation on the cluster's hosts
//! takes. Secrets are for NixOS hosts: a secret its imports hold is left out of its files.

use std::collections::BTreeSet;

use identity::{Name, UserName};
use protocol::process::File;
use serde::{Serialize, Serializer};
use strum::Display;

use crate::host::Architecture;
use crate::resolution::Pin;

/// The platform a darwin host builds for: an architecture on Darwin, as nix spells the pair and
/// nixpkgs' `hostPlatform` takes it. `Display` and serde write that spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Display)]
pub enum Platform {
    /// 64-bit x86 Darwin, `x86_64-darwin`.
    #[strum(serialize = "x86_64-darwin")]
    X86_64Darwin,
    /// 64-bit ARM Darwin, `aarch64-darwin`.
    #[strum(serialize = "aarch64-darwin")]
    Aarch64Darwin,
}

impl From<Architecture> for Platform {
    /// Returns the platform a darwin host of `architecture` builds for.
    fn from(architecture: Architecture) -> Self {
        match architecture {
            Architecture::X86_64 => Platform::X86_64Darwin,
            Architecture::Aarch64 => Platform::Aarch64Darwin,
        }
    }
}

impl Serialize for Platform {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// A darwin host, resolved: its name, what it builds for, the nix-darwin that composes it, what
/// its imports compose, and its users.
///
/// [`Declaration::darwin_hosts`](crate::Declaration::darwin_hosts) returns every darwin host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub(crate) name: Name,
    pub(crate) platform: Platform,
    pub(crate) nix_darwin: Pin,
    pub(crate) modules: Vec<String>,
    pub(crate) packages: BTreeSet<String>,
    pub(crate) users: Vec<UserName>,
    pub(crate) files: Vec<File>,
    pub(crate) secrets: Vec<String>,
}

impl Host {
    /// Returns the host's name, its `networking.hostName`.
    #[must_use]
    pub fn name(&self) -> &Name {
        &self.name
    }

    /// Returns the platform the host builds for.
    #[must_use]
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// Returns the nix-darwin pin, `[cluster] nix-darwin`: the nix-darwin that composes the host.
    #[must_use]
    pub fn nix_darwin(&self) -> &Pin {
        &self.nix_darwin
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

    /// Returns the users whose files it carries, in the order the host declares them.
    #[must_use]
    pub fn users(&self) -> &[UserName] {
        &self.users
    }

    /// Returns the managed files its imports hold, in import order, each a link to its store
    /// copy. None is a secret: the host holds no seed to open one, so [`Host::secrets`] are left
    /// out.
    #[must_use]
    pub fn files(&self) -> &[File] {
        &self.files
    }

    /// Returns the secrets its imports hold, each by its source, infra-relative, in import
    /// order. None is placed on the host: secrets are for NixOS hosts.
    #[must_use]
    pub fn secrets(&self) -> &[String] {
        &self.secrets
    }
}
