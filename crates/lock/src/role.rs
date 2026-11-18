//! [`Roles`]: the roles one host holds, each with what lock resolves for it. The cluster's roles,
//! by host name, are `protocol::Roles`, which `cluster.toml`'s `[roles]` declares.

use std::collections::BTreeSet;

use nix::Platform;
use serde::{Deserialize, Serialize};

/// The roles one host holds: whether it holds the log, whether it is an object host, and the
/// builder's inputs on a builder. `build`'s host configuration holds it as it is, and renders it
/// as TOML, which omits a role the host lacks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Roles {
    /// Whether the host holds the log.
    #[serde(default, skip_serializing_if = "is_false")]
    pub log: bool,
    /// Whether the host is an object host.
    #[serde(default, skip_serializing_if = "is_false")]
    pub object: bool,
    /// The builder's inputs, on a builder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builder: Option<Builder>,
}

/// Returns whether `value` is false, which TOML omits.
fn is_false(value: &bool) -> bool {
    !value
}

/// The builder's inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Builder {
    /// The platforms the builder builds for under emulation: those of the hosts assigned to it
    /// other than its own, NixOS's `boot.binfmt.emulatedSystems`.
    pub emulated_systems: BTreeSet<Platform>,
}
