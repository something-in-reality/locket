//! The system records: [`Declaration`], [`Deploy`], [`Status`] and [`Provision`], each a
//! `Format` on its own topic, and each `Display` as one line.

use std::fmt;

use identity::{Format, Host, Id};
use log::{Offset, Payload};
use nix::{FlakeRef, StorePath, System};
use object::Closure;
use serde::{Deserialize, Serialize};

use crate::topology::Topology;

/// The operator's record of a published declaration: the store path of the published directory,
/// its closure in the object store, the belmont it pins, and the cluster's topology. The newest
/// `Declaration` is the cluster's declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declaration {
    /// The store path of the published directory.
    pub source: StorePath,
    /// The closure of `source`.
    pub closure: Closure,
    /// The belmont that resolved the declaration, which evaluates it.
    pub belmont: FlakeRef,
    /// The hosts, their roles, the apps and the operator's endpoints.
    pub topology: Topology,
}

impl Format for Declaration {
    const NAME: &'static str = "a declaration";
}

impl Payload for Declaration {
    const TOPIC: &'static str = "declaration";
}

/// A builder's record of one host's system: the host, the offset of the `Declaration` it was built
/// from, and the system with the closure that holds it, or the build's error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deploy {
    /// The host that runs the system.
    pub host: Id<Host>,
    /// The offset of the `Declaration` the system was built from.
    pub declaration: Offset,
    /// The system and its closure, or why the build failed.
    pub result: Result<(System, Closure), String>,
}

impl Format for Deploy {
    const NAME: &'static str = "a deploy";
}

impl Payload for Deploy {
    const TOPIC: &'static str = "deploy";
}

/// A host's record of the system it runs: the system it switched to, or the reason the switch
/// failed. Its author is the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The system the host switched to, or tried to.
    pub system: System,
    /// Whether the switch succeeded, or why it failed.
    pub result: Result<(), String>,
}

impl Format for Status {
    const NAME: &'static str = "a status";
}

impl Payload for Status {
    const TOPIC: &'static str = "status";
}

/// The provisioner's record of a reconciliation: the offset of the `Declaration` it reconciled the
/// provider accounts to, and whether it succeeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provision {
    /// The offset of the `Declaration` reconciled.
    pub declaration: Offset,
    /// Whether the reconciliation succeeded, or why it failed.
    pub result: Result<(), String>,
}

impl Format for Provision {
    const NAME: &'static str = "a provision";
}

impl Payload for Provision {
    const TOPIC: &'static str = "provision";
}

impl fmt::Display for Declaration {
    /// Writes `<source> as <closure>, belmont <belmont>, hosts <name> <name>...`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} as {}, belmont {}, hosts",
            self.source, self.closure, self.belmont
        )?;
        for name in self.topology.hosts().keys() {
            write!(f, " {name}")?;
        }
        Ok(())
    }
}

impl fmt::Display for Deploy {
    /// Writes `<host> from declaration <offset>: <system> as <closure>`, or
    /// `<host> from declaration <offset> failed: <error>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} from declaration {}", self.host, self.declaration)?;
        match &self.result {
            Ok((system, closure)) => write!(f, ": {system} as {closure}"),
            Err(error) => write!(f, " failed: {}", error.escape_debug()),
        }
    }
}

impl fmt::Display for Status {
    /// Writes `running <system>`, or `failed to switch to <system>: <error>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.result {
            Ok(()) => write!(f, "running {}", self.system),
            Err(error) => write!(
                f,
                "failed to switch to {}: {}",
                self.system,
                error.escape_debug()
            ),
        }
    }
}

impl fmt::Display for Provision {
    /// Writes `provisioned declaration <offset>`, or
    /// `failed to provision declaration <offset>: <error>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.result {
            Ok(()) => write!(f, "provisioned declaration {}", self.declaration),
            Err(error) => write!(
                f,
                "failed to provision declaration {}: {}",
                self.declaration,
                error.escape_debug()
            ),
        }
    }
}
