//! The records: [`Declaration`], with each host's [`Build`], [`Deploy`] and [`Status`], each a
//! `Format` on its own topic, and each `Display` as one line.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use identity::{EndpointId, Format, Host, Id, Name};
use log::{Offset, Payload};
use nix::{Derivation, System};
use object::Closure;
use serde::{Deserialize, Serialize};

use crate::fold::{Deploys, Statuses};
use crate::topology::{Role, Topology};

/// The record of a published declaration, which a `belmont` process the cluster's key signed
/// appends: the cluster's topology, and the build of each host's system. The newest
/// `Declaration` is the cluster's declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declaration {
    /// The hosts and their roles.
    pub topology: Topology,
    /// The build of each host's system, by the host's name.
    pub builds: BTreeMap<Name, Build>,
}

/// One host's system as `belmont apply` evaluated it: the derivation, whose output is the system,
/// the derivation's closure in the object store, and the builder that builds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// The system's derivation: its `.drv` file and the toplevel it builds.
    pub derivation: Derivation<System>,
    /// The closure of the derivation's `.drv` file: every derivation and source the system is
    /// built from.
    pub closure: Closure,
    /// The builder that builds the system, or none when the cluster declares no builder.
    pub builder: Option<Name>,
}

impl Build {
    /// Returns the system the derivation builds.
    #[must_use]
    pub fn system(&self) -> System {
        System::from(self.derivation.out_path().clone())
    }
}

impl Format for Declaration {
    const NAME: &'static str = "a declaration";
    const VERSION: u32 = 2;
}

impl Declaration {
    /// Returns each host whose build this declaration assigns to `builder`, with its build, in the
    /// order of the hosts' names. A build naming a host or a builder the topology lacks is
    /// assigned to none.
    pub(crate) fn assigned(&self, builder: Id<Host>) -> impl Iterator<Item = (Id<Host>, &Build)> {
        let hosts = self.topology.hosts();
        self.builds
            .iter()
            .filter(move |(_, build)| {
                build
                    .builder
                    .as_ref()
                    .and_then(|name| hosts.get(name))
                    .is_some_and(|id| *id == builder)
            })
            .filter_map(|(name, build)| Some((*hosts.get(name)?, build)))
    }

    /// Returns the closures `holder` tags in its blob store, the newest declaration being `self`.
    ///
    /// An object host tags the closure of every build, and for each host the topology names, the
    /// closure of its newest successful `Deploy` and of the system its newest successful `Status`
    /// names. A builder tags the closure of each build assigned to it, and the closures of the
    /// systems of each host whose newest `Deploy` it authored. Any other host tags nothing.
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
        let derivations: Vec<Closure> = if object {
            self.builds.values().map(|build| build.closure).collect()
        } else {
            let assigned = self.assigned(holder);
            assigned.map(|(_, build)| build.closure).collect()
        };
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
        derivations.into_iter().chain(systems).collect()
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
    /// Writes `hosts <name>: <system> by <builder>, ...`, each build in the order of the hosts'
    /// names, `by none` for a build without a builder.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "hosts")?;
        for (index, (name, build)) in self.builds.iter().enumerate() {
            let separator = if index == 0 { " " } else { ", " };
            write!(f, "{separator}{name}: {} by ", build.derivation.out_path())?;
            match &build.builder {
                Some(builder) => write!(f, "{builder}")?,
                None => write!(f, "none")?,
            }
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
