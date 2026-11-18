//! The records: [`Declaration`], [`Deploy`] and [`Status`], each a `Format` on its own topic,
//! and each `Display` as one line.

use std::collections::BTreeSet;
use std::fmt;

use identity::{EndpointId, Format, Host, Id};
use log::{Offset, Payload};
use nix::{FlakeRef, StorePath, System};
use object::Closure;
use serde::{Deserialize, Serialize};

use crate::fold::{Deploys, Statuses};
use crate::topology::{Role, Topology};

/// The record of a published declaration, which a `belmont` process the cluster's key signed
/// appends: the store path of the published directory, its closure in the blob store, the
/// belmont it pins, and the cluster's topology. The newest `Declaration` is the cluster's
/// declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declaration {
    /// The store path of the published directory.
    pub source: StorePath,
    /// The closure of `source`.
    pub closure: Closure,
    /// The belmont that resolved the declaration, which evaluates it.
    pub belmont: FlakeRef,
    /// The hosts and their roles.
    pub topology: Topology,
}

impl Format for Declaration {
    const NAME: &'static str = "a declaration";
    const VERSION: u32 = 2;
}

impl Declaration {
    /// Returns the closures `holder` tags in its blob store, the newest declaration being `self`.
    ///
    /// An object host tags the declaration's closure, and for each host the topology names, the
    /// closure of its newest successful `Deploy` and of the system its newest successful `Status`
    /// names. A builder tags the same for each host whose newest `Deploy` it authored. Any other
    /// host tags nothing.
    #[must_use]
    pub fn keep(
        &self,
        deploys: &Deploys,
        statuses: &Statuses,
        holder: Id<Host>,
    ) -> BTreeSet<Closure> {
        let topology = &self.topology;
        let holds = |role| {
            topology
                .name(&holder.into())
                .is_some_and(|name| topology.holds(role, name))
        };
        let (object, builder) = (holds(Role::Object), holds(Role::Builder));
        let authored = |host: Id<Host>| {
            builder
                && deploys
                    .get(host)
                    .is_some_and(|deploy| deploy.author == EndpointId::from(holder))
        };
        let systems = topology
            .hosts()
            .values()
            .copied()
            .filter(|host| object || authored(*host))
            .flat_map(|host| {
                let deployed = deploys
                    .succeeded(host)
                    .and_then(|deploy| deploy.payload.result.as_ref().ok())
                    .map(|(_, closure)| *closure);
                let running = statuses.running(host).and_then(|status| {
                    deploys
                        .deployed(host, &status.payload.system)
                        .map(|(_, closure)| closure)
                });
                deployed.into_iter().chain(running)
            });
        object
            .then_some(self.closure)
            .into_iter()
            .chain(systems)
            .collect()
    }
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
