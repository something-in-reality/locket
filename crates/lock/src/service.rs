//! The services a cluster runs, and where. Every service names its hosts the
//! same way; the ones with knobs extend that, none escape it. The cards those
//! hosts carry are what [`Topology`] derives the cluster's endpoints from.

use std::fmt;

use identity::{EndpointId, Name};
use serde::{Deserialize, Serialize, Serializer};

use crate::manifest;

/// The services belmont composes. A cluster names the ones it runs, and the
/// grammar names no others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Service {
    /// The log: the single source of truth in motion.
    Log,
    /// The object store: content-addressed bytes, replicated.
    Object,
    /// The builder: watches remote main and builds what is due.
    Builder,
}

impl Service {
    /// Every service, in the order the grammar writes them.
    pub const ALL: [Service; 3] = [Service::Log, Service::Object, Service::Builder];

    /// Returns the service's name, as the declaration and the lock spell it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Service::Log => "log",
            Service::Object => "object",
            Service::Builder => "builder",
        }
    }

    /// Returns whether the service runs on more than one host.
    ///
    /// The object store keeps replicas, and the log and the builder are one
    /// host each.
    pub(crate) fn replicated(self) -> bool {
        matches!(self, Service::Object)
    }
}

impl fmt::Display for Service {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

/// The services a cluster runs, and where.
///
/// Each table is optional in the grammar, so a cluster being stood up locks
/// with the ones it has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Services {
    /// `[services.log]`, where the cluster runs one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<ServiceHosts>,
    /// `[services.object]`, where the cluster runs one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<Object>,
    /// `[services.builder]`, where the cluster runs one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builder: Option<Builder>,
}

impl Services {
    /// Returns the hosts a service runs on, or `None` where the cluster does
    /// not run it.
    #[must_use]
    pub fn hosts(&self, service: Service) -> Option<&[Name]> {
        match service {
            Service::Log => self.log.as_ref().map(|s| s.hosts.as_slice()),
            Service::Object => self.object.as_ref().map(|s| s.hosts.as_slice()),
            Service::Builder => self.builder.as_ref().map(|s| s.hosts.as_slice()),
        }
    }

    /// Returns each service the cluster runs, with its hosts.
    pub fn declared(&self) -> impl Iterator<Item = (Service, &[Name])> {
        Service::ALL
            .into_iter()
            .filter_map(|service| self.hosts(service).map(|hosts| (service, hosts)))
    }
}

impl From<&manifest::Services> for Services {
    fn from(declared: &manifest::Services) -> Self {
        Services {
            log: declared.log.as_ref().map(ServiceHosts::from),
            object: declared.object.as_ref().map(Object::from),
            builder: declared.builder.as_ref().map(Builder::from),
        }
    }
}

/// A service's placement: the hosts that run it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceHosts {
    /// The hosts that run the service.
    pub hosts: Vec<Name>,
}

impl From<&manifest::Service> for ServiceHosts {
    fn from(declared: &manifest::Service) -> Self {
        ServiceHosts {
            hosts: declared.hosts.clone(),
        }
    }
}

/// The object store: its replicas and the days an unrooted object is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Object {
    /// The replicas that hold the store.
    pub hosts: Vec<Name>,
    /// Kebab, as the declaration writes it and as the nix module reads it: one
    /// spelling from `cluster.toml` through the lock to `nix/`.
    #[serde(rename = "grace-days")]
    pub grace_days: u32,
}

impl From<&manifest::Object> for Object {
    fn from(declared: &manifest::Object) -> Self {
        Object {
            hosts: declared.hosts.clone(),
            grace_days: declared.grace_days,
        }
    }
}

/// The builder: its hosts and the knobs its builds run under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Builder {
    /// The host that runs the builder.
    pub hosts: Vec<Name>,
    /// nix `--max-jobs`: concurrent derivations.
    pub jobs: u32,
    /// nix `--cores`: cores per derivation; 0 gives each job the machine.
    pub cores: u32,
}

impl From<&manifest::Builder> for Builder {
    fn from(declared: &manifest::Builder) -> Self {
        Builder {
            hosts: declared.hosts.clone(),
            jobs: declared.jobs,
            cores: declared.cores,
        }
    }
}

/// Where the cluster's services are.
///
/// Endpoint ids derived from the cards, which is what a host is told at boot
/// and what an operator dials. It rides the build input nix evaluates, so an
/// endpoint id renders as the text [`identity::EndpointId`] displays, the text
/// the daemon's option parses back, under every serializer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Topology {
    /// The log hosts' endpoint ids.
    #[serde(serialize_with = "displayed")]
    pub log: Vec<EndpointId>,
    /// The object replicas' endpoint ids.
    #[serde(serialize_with = "displayed")]
    pub object: Vec<EndpointId>,
}

/// Renders endpoint ids as the text they display.
///
/// iroh's key type asks the serializer whether it is human-readable and emits
/// its bytes where it is not, so the rendering is fixed here rather than left
/// to the format the caller reached for.
fn displayed<S: Serializer>(ids: &[EndpointId], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(ids.iter().map(EndpointId::to_string))
}
