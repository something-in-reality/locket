//! What a project has of the locket's machines, as its resources say.
//!
//! A resource is the locket's by its label `locket`, whose value is the locket's id, or, of a kind without
//! labels, by its description, the locket's owner text. An instance, a staging bucket and a boot image are
//! labelled with their host too; an address and a firewall rule name it, `<locket>-<host>`.

use std::collections::{BTreeMap, BTreeSet};

use locket::schema::declaration::{Platform, Ports};
use locket::schema::identity::{self, Id};
use maker::{Found, Things};

use super::{Instance, Machine, NETWORK, Staged, thing};
use crate::State;
use crate::client::{Client, STORAGE};
use crate::error::Result;
use crate::wire::{self, Aggregated};

/// The label of a resource of the locket's, whose value is the locket's id in z-base-32.
pub(crate) const LOCKET: &str = "locket";

/// The label of an instance or a staging bucket whose value is its host.
pub(crate) const HOST: &str = "locket-host";

/// The label of an instance whose value is its platform.
pub(crate) const PLATFORM: &str = "locket-platform";

/// The status of an image from which a disk can be made.
const READY: &str = "READY";

/// The status of a stopped instance.
const STOPPED: &str = "TERMINATED";

/// The locket whose machines are made: its name, which its resources' names begin with, and its id, which
/// marks them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Locket {
    pub(crate) name: String,
    pub(crate) id: Id<identity::Locket>,
}

impl Locket {
    /// Returns the name of the instance, address, firewall rule and disk of the machine of `host`.
    pub(crate) fn machine(&self, host: &str) -> String {
        format!("{}-{host}", self.name)
    }

    /// Returns the name of the image that the disk of the machine of `host` is made from.
    pub(crate) fn boot(&self, host: &str) -> String {
        format!("{}-boot", self.machine(host))
    }

    /// Returns the name of the staging bucket of the machine of `host` in `project`.
    pub(crate) fn staging(&self, project: &str, host: &str) -> String {
        format!("{project}-{}", self.machine(host))
    }

    /// Returns the value of the label [`LOCKET`].
    pub(crate) fn label(&self) -> String {
        self.id.to_z32()
    }

    /// Returns the description of a resource of the locket's.
    pub(crate) fn owner(&self) -> String {
        infrastructure::owner(&self.id)
    }

    /// Returns whether `labels` are those of a resource of the locket's.
    pub(crate) fn labels(&self, labels: &BTreeMap<String, String>) -> bool {
        labels.get(LOCKET) == Some(&self.label())
    }

    /// Returns whether `description` is that of a resource of the locket's.
    pub(crate) fn marks(&self, description: Option<&str>) -> bool {
        description.is_some_and(|description| infrastructure::is_owner(description, &self.id))
    }
}

/// The resources of a project that machines are made of, as it lists them.
#[derive(Debug, Clone, Default)]
pub(crate) struct Listed {
    /// The project's id.
    pub(crate) project: String,
    pub(crate) instances: Vec<wire::Instance>,
    pub(crate) firewalls: Vec<wire::Firewall>,
    pub(crate) addresses: Vec<wire::Address>,
    pub(crate) networks: Vec<wire::Network>,
    pub(crate) images: Vec<wire::Image>,
    pub(crate) buckets: Vec<wire::Bucket>,
}

impl Listed {
    /// Reads them from the project of `client`.
    ///
    /// # Errors
    ///
    /// Returns the error of the project's APIs.
    pub(crate) async fn read(client: &Client) -> Result<Listed> {
        let project = client.project().to_owned();
        let (instances, addresses) = (
            client.aggregated("instances"),
            client.aggregated("addresses"),
        );
        Ok(Listed {
            instances: client.list::<Aggregated<_>>(&instances).await?,
            firewalls: client
                .list::<Vec<_>>(&client.compute("global/firewalls"))
                .await?,
            addresses: client.list::<Aggregated<_>>(&addresses).await?,
            networks: client
                .list::<Vec<_>>(&client.compute("global/networks"))
                .await?,
            images: client
                .list::<Vec<_>>(&client.compute("global/images"))
                .await?,
            buckets: client
                .list::<Vec<_>>(&format!("{STORAGE}b?project={project}"))
                .await?,
            project,
        })
    }
}

/// What a project has with the names of the machine of one host.
#[derive(Default)]
struct Has {
    machine: Machine,
    /// Whether some of it is not the locket's.
    foreign: bool,
}

/// Returns what `listed` has of the machines of `locket`: those it made, or began to make, and what has a
/// name that the machine of one of `hosts` needs.
pub(crate) fn found<'a>(
    listed: &Listed,
    locket: &Locket,
    hosts: impl IntoIterator<Item = &'a String>,
) -> Things<State> {
    let mut machines: BTreeMap<String, Has> = BTreeMap::new();
    let names: BTreeSet<String> = hosts.into_iter().map(|host| locket.machine(host)).collect();
    // Calls `write` with what the project has of the machine that a resource belongs to: one named `name`,
    // which is the locket's if `ours`.
    let mut of = |name: &str, ours: bool, write: &dyn Fn(&mut Machine)| {
        let prefix = format!("{}-", locket.name);
        let Some(host) = name.strip_prefix(&prefix) else {
            return;
        };
        if ours || names.contains(name) {
            let has = machines.entry(host.to_owned()).or_default();
            has.foreign |= !ours;
            write(&mut has.machine);
        }
    };
    for instance in &listed.instances {
        let ours = locket.labels(&instance.labels);
        of(&instance.name, ours, &|machine| {
            machine.instance = read(instance)
        });
    }
    for rule in &listed.firewalls {
        let ours = locket.marks(rule.description.as_deref());
        of(&rule.name, ours, &|machine| {
            machine.ports = Some(admitted(rule))
        });
    }
    for address in &listed.addresses {
        let ours = locket.marks(address.description.as_deref());
        let region = address.region.as_deref().map(last);
        of(&address.name, ours, &|machine| {
            machine.addresses.extend(region.map(str::to_owned));
        });
    }
    for image in &listed.images {
        let Some(name) = image.name.strip_suffix("-boot") else {
            continue;
        };
        if locket.labels(&image.labels) {
            let ready = image.status.as_deref() == Some(READY);
            let ready = ready
                .then(|| platform(image.architecture.as_deref()?))
                .flatten();
            of(name, true, &|machine| {
                machine.staged = Staged {
                    image: true,
                    ready,
                    ..machine.staged.clone()
                };
            });
        }
    }
    for bucket in listed
        .buckets
        .iter()
        .filter(|bucket| locket.labels(&bucket.labels))
    {
        let host = bucket.labels.get(HOST);
        if let Some(host) = host.filter(|host| locket.staging(&listed.project, host) == bucket.name)
        {
            of(&locket.machine(host), true, &|machine| {
                machine.staged.bucket = true
            });
        }
    }
    let machines = machines
        .into_iter()
        .map(|(host, Has { machine, foreign })| {
            (thing(&host), marked(State::Machine(machine), !foreign))
        });
    let network = listed
        .networks
        .iter()
        .find(|network| network.name == locket.name);
    let network = network.map(|network| {
        let ours = locket.marks(network.description.as_deref());
        (NETWORK.to_owned(), marked(State::Network, ours))
    });
    machines.chain(network).collect()
}

/// Returns `state` as the locket's if `ours`, and as someone else's otherwise.
fn marked(state: State, ours: bool) -> Found<State> {
    if ours {
        Found::ours(state)
    } else {
        Found::theirs(state)
    }
}

/// Returns `instance` as a machine's, or `None` if it does not say what one does.
fn read(instance: &wire::Instance) -> Option<Instance> {
    let boot = instance.disks.iter().find(|disk| disk.boot);
    Some(Instance {
        platform: instance.labels.get(PLATFORM)?.parse().ok()?,
        zone: last(&instance.zone).parse().ok()?,
        machine_type: last(&instance.machine_type).to_owned(),
        disk: boot.and_then(|disk| disk.disk_size_gb.as_deref()?.parse().ok()),
        running: instance.status != STOPPED,
    })
}

/// Returns the platform whose machines boot an image of `architecture`, as Compute Engine names it.
fn platform(architecture: &str) -> Option<Platform> {
    [Platform::Aarch64Linux, Platform::X8664Linux]
        .into_iter()
        .find(|&platform| self::architecture(platform) == Some(architecture))
}

/// Returns Compute Engine's name for the architecture of `platform`, or `None` for one it does not run.
pub(crate) fn architecture(platform: Platform) -> Option<&'static str> {
    match platform {
        Platform::Aarch64Linux => Some("ARM64"),
        Platform::X8664Linux => Some("X86_64"),
        Platform::Aarch64Darwin => None,
    }
}

/// Returns the ports that `rule` admits.
fn admitted(rule: &wire::Firewall) -> Ports {
    let of = |protocol: &str| {
        let allowed = rule
            .allowed
            .iter()
            .filter(|allowed| allowed.protocol == protocol);
        let ports = allowed.flat_map(|allowed| &allowed.ports);
        ports.filter_map(|port| port.parse().ok()).collect()
    };
    Ports {
        tcp: of("tcp"),
        udp: of("udp"),
    }
}

/// Returns the last segment of `link`, a Compute Engine URL or a bare name.
fn last(link: &str) -> &str {
    link.rsplit('/').next().unwrap_or(link)
}
