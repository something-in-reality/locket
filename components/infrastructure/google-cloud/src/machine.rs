//! A host's machine as a Compute Engine instance: the names and labels of its resources, the
//! resources that exist in the project, the request body that creates it, its snapshot schedule,
//! and how a plan shows it.
//!
//! A machine's settings are [`Settings`]: its zone, its machine type, the size of its boot disk
//! (the image's size if none is configured), and the snapshot schedule of its boot disk. Its
//! instance is `<locket>-<host>`, labelled with the locket's id, the host and the platform. Its
//! boot disk is created from the image `<locket>-<host>-boot`, which is imported from the image
//! sent with the creating request and deleted once the instance is created. A plan shows a machine
//! whose boot image or staging bucket remains as `staged`, and changes it to delete them, and one
//! whose instance is stopped as `stopped`, and changes it to start it. The instance is on the
//! locket's network, `<locket>`, in auto mode with an MTU of 1500, whose description is the
//! locket's owner text; the network is created before the locket's first machine and deleted after
//! its last. The machine's ports are admitted from any address by the firewall rule
//! `<locket>-<host>` on the locket's network, which targets the instance's tag of the same name and
//! whose description is the locket's owner text. Its external address is the static, premium-tier
//! address `<locket>-<host>` in the region of its zone, whose description is the locket's owner
//! text. The address is reserved before the instance is created and released after it is deleted,
//! so a re-created machine keeps its address. Its snapshot schedule is the resource policy
//! `<locket>-<host>` in the region of its zone, whose description is the locket's owner text. The
//! policy is created after the instance, attached to its boot disk, and deleted after the instance.
//! It takes snapshots starting at midnight UTC, labels each snapshot with the locket's id and the
//! host, and deletes each snapshot after its retention period. A change of zone or platform
//! replaces the instance. The old instance is deleted once the boot image of the new one is
//! imported, before the new one is created, because the address can be on only one instance at a
//! time, and the address is kept if the region is unchanged. The machine type, a larger disk, the
//! snapshot schedule and the ports change in place, where its new machine type takes the type of
//! boot disk it has.
//!
//! A machine that is not configured exists while any of its resources does, so a plan deletes
//! what remains of one whose instance is gone ([`Remains`]), as after a deletion that failed after
//! it deleted the instance.

use std::collections::{BTreeMap, BTreeSet};

use bytesize::ByteSize;
use infrastructure::Found;
use jiff::SignedDuration;
use locket::schema::identity::{self, Id};
use locket::schema::provider::Resource;
use locket::schema::provider::machine::{self as machines, KIND, Platform, Ports};
use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::settings::{Schedule, Settings, Zone};
use crate::wire::{
    Address, Allowed, Bucket, Disk, Enabled, Every, Firewall, IamConfiguration, Image, Instance,
    Network, NewAddress, NewBucket, NewFirewall, NewNetwork, NewPolicy, Reschedule, ResourcePolicy,
    RetentionPolicy, SchedulePolicy, SnapshotProperties, SoftDeletePolicy,
};

/// A machine with its settings parsed: one the locket configures, or one the project has.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Machine {
    /// The host the machine runs.
    pub(crate) host: String,
    /// The machine's platform.
    pub(crate) platform: Platform,
    /// The machine's settings.
    pub(crate) settings: Settings,
    /// The ports the machine admits from any address.
    pub(crate) ports: Ports,
    /// Whether the project still has what the machine's creation staged: its boot image or its
    /// staging bucket. A configured machine has neither, so a plan changes a machine that has
    /// either, and the change deletes them.
    pub(crate) staged: bool,
    /// Whether the machine's instance is stopped, as one is whose change of machine type failed
    /// before it started again. A configured machine is not, so a plan changes a stopped machine,
    /// and the change starts it.
    pub(crate) stopped: bool,
}

/// What the project has of the machine of a host whose instance is gone, as after a deletion
/// or a creation that failed part of the way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Remains {
    /// The host.
    pub(crate) host: String,
    /// The kind of each of the machine's resources that remains: `address`, `firewall rule`,
    /// `snapshot schedule`, `staging bucket` or `boot image`.
    pub(crate) resources: BTreeSet<&'static str>,
}

/// The resources a project has with the names of a configured machine that the locket did not
/// create: its network, or its instance, address, snapshot schedule or firewall rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Foreign {
    /// The host.
    pub(crate) host: String,
    /// Each resource, as its kind and its name in backticks: ``address `test-forge` ``.
    pub(crate) resources: Vec<String>,
}

/// A host's machine as it exists in the project: a machine with its instance, what remains of
/// one whose instance is gone, or what the project has with its names that the locket did not
/// create.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Compared {
    /// A machine with its instance in the project.
    Machine(Machine),
    /// What remains of a machine whose instance is gone.
    Remains(Remains),
    /// What the project has with the names of a configured machine that the locket did not
    /// create.
    Foreign(Foreign),
}

impl From<Machine> for Compared {
    fn from(machine: Machine) -> Compared {
        Compared::Machine(machine)
    }
}

impl Compared {
    /// Returns the machine's host.
    pub(crate) fn host(&self) -> &str {
        match self {
            Compared::Machine(machine) => &machine.host,
            Compared::Remains(remains) => &remains.host,
            Compared::Foreign(foreign) => &foreign.host,
        }
    }

    /// Returns the machine, or `None` for what remains of one or what the locket did not create.
    pub(crate) fn machine(&self) -> Option<&Machine> {
        match self {
            Compared::Machine(machine) => Some(machine),
            Compared::Remains(_) | Compared::Foreign(_) => None,
        }
    }

    /// Returns the machine as a plan shows it ([`resource`]), what remains of one, or what the
    /// locket did not create: the kind `machine`, its host, and a state that lists the resources
    /// that remain, or those the locket did not create.
    pub(crate) fn resource(&self) -> Resource {
        let state = match self {
            Compared::Machine(machine) => return resource(machine),
            Compared::Remains(remains) => {
                let resources: Vec<&str> = remains.resources.iter().copied().collect();
                format!("remains: {}", resources.join(", "))
            }
            Compared::Foreign(foreign) => foreign.resources.join(", "),
        };
        Resource {
            kind: KIND.to_owned(),
            name: self.host().to_owned(),
            state,
        }
    }
}

/// A change of a host's machine, as a plan pairs what exists with what is configured.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Changed<'c> {
    /// Creates the machine.
    Create(&'c Machine),
    /// Changes the machine in place.
    Update(&'c Compared, &'c Machine),
    /// Deletes the machine's instance and creates it again.
    Replace(&'c Compared, &'c Machine),
    /// Deletes the machine, or what remains of it.
    Delete(&'c Compared),
}

/// The label on the resources the locket creates. Its value is the locket's id in z-base-32.
pub(crate) const LOCKET: &str = "locket";

/// The MTU of the locket's network.
const MTU: u16 = 1500;

/// The locket for which the provider creates resources: its name, which is used in the
/// resources' names, and its id, which is used in their owner text and labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Locket {
    pub(crate) name: String,
    pub(crate) id: Id<identity::Locket>,
}

impl Locket {
    /// Returns the locket's owner text, used as the description of the resources it creates.
    pub(crate) fn owner(&self) -> String {
        infrastructure::owner(&self.id)
    }

    /// Returns whether `description` is the locket's owner text.
    pub(crate) fn marks(&self, description: Option<&str>) -> bool {
        description.is_some_and(|description| infrastructure::is_owner(description, &self.id))
    }

    /// Returns the value of the label [`LOCKET`] on the resources the locket creates: its id in
    /// z-base-32.
    pub(crate) fn label(&self) -> String {
        self.id.to_z32()
    }

    /// Returns whether `labels` contain the label [`LOCKET`] with the locket's id.
    pub(crate) fn labels(&self, labels: &BTreeMap<String, String>) -> bool {
        labels.get(LOCKET) == Some(&self.label())
    }
}

/// The label on an instance, a staging bucket or a snapshot whose value is the host it belongs
/// to.
pub(crate) const HOST: &str = "locket-host";

/// The label on an instance whose value is its platform.
const PLATFORM: &str = "locket-platform";

/// The machine series whose disks are Hyperdisk; these series do not support Persistent Disk.
const HYPERDISK: [&str; 9] = ["c4", "c4a", "c4d", "n4", "n4a", "n4d", "m4", "x4", "h4d"];

/// The start time of a snapshot schedule's cycle, in UTC.
const START: &str = "00:00";

/// The status of an image from which disks can be created.
const READY: &str = "READY";

/// The status of an instance that is stopped.
const STOPPED: &str = "TERMINATED";

/// The project's resources that make up the locket's machines, as the project lists them.
#[derive(Debug, Clone, Default)]
pub(crate) struct Listed {
    /// The project's id, which is part of the names of its staging buckets.
    pub(crate) project: String,
    /// The project's instances in every zone.
    pub(crate) instances: Vec<Instance>,
    /// The project's firewall rules.
    pub(crate) firewalls: Vec<Firewall>,
    /// The project's reserved addresses in every region.
    pub(crate) addresses: Vec<Address>,
    /// The project's disks in every zone.
    pub(crate) disks: Vec<Disk>,
    /// The project's resource policies in every region.
    pub(crate) policies: Vec<ResourcePolicy>,
    /// The project's networks.
    pub(crate) networks: Vec<Network>,
    /// The project's images.
    pub(crate) images: Vec<Image>,
    /// The project's Cloud Storage buckets, including staging buckets.
    pub(crate) buckets: Vec<Bucket>,
}

/// One request or upload that brings a host's machine toward its declared state.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    /// Creates the locket's network ([`auto_network`]).
    MakeNetwork(NewNetwork),
    /// Reserves the host's external address in `region` ([`reservation`]).
    Reserve { region: String, address: NewAddress },
    /// Releases the external address `name` in `region`.
    Release { region: String, name: String },
    /// Creates the host's staging bucket ([`staging_bucket`]).
    MakeBucket(NewBucket),
    /// Uploads the image sent with the request to `bucket`, and imports it as the boot image
    /// `name` for `architecture`.
    ImportBoot {
        name: String,
        bucket: String,
        architecture: &'static str,
    },
    /// Makes the instance `name` of `machine`, its boot disk from the image `boot`, with the
    /// external address `name` of its region.
    Insert {
        name: String,
        machine: Machine,
        boot: String,
    },
    /// Stops the instance `name` in `zone`.
    Stop { zone: Zone, name: String },
    /// Sets the machine type of the stopped instance `name` in `zone`.
    SetMachineType {
        zone: Zone,
        name: String,
        machine_type: String,
    },
    /// Starts the instance `name` in `zone`.
    Start { zone: Zone, name: String },
    /// Deletes the instance `name` in `zone`, together with the disks deleted along with it.
    DeleteInstance { zone: Zone, name: String },
    /// Grows the disk `name` in `zone` to `gib` GiB.
    Resize { zone: Zone, name: String, gib: u64 },
    /// Creates the firewall rule ([`firewall`]).
    MakeRule(NewFirewall),
    /// Changes the firewall rule `name` to `rule` ([`firewall`]).
    ChangeRule { name: String, rule: NewFirewall },
    /// Deletes the firewall rule `name`.
    DeleteRule(String),
    /// Creates the snapshot schedule `policy` in `region` ([`schedule`]).
    MakeSchedule { region: String, policy: NewPolicy },
    /// Changes the snapshot schedule at `policy`, its path below the project, to `schedule`
    /// ([`reschedule`]).
    ChangeSchedule {
        policy: String,
        schedule: Reschedule,
    },
    /// Attaches the snapshot schedule at `policy` to the disk `disk` in `zone`.
    Attach {
        zone: Zone,
        disk: String,
        policy: String,
    },
    /// Detaches the snapshot schedule at `policy` from the disk `disk` in `zone`.
    Detach {
        zone: Zone,
        disk: String,
        policy: String,
    },
    /// Deletes the snapshot schedule at `policy`.
    DeleteSchedule(String),
    /// Deletes the staging bucket `bucket`, with the archives staged in it.
    Unstage { bucket: String },
    /// Deletes the image `name`.
    DeleteImage(String),
    /// Deletes the network `name`.
    DeleteNetwork(String),
}

/// Returns the name of the staging bucket of `host` in `project`, in the locket `locket`:
/// `<project>-<locket>-<host>`.
pub(crate) fn staging(project: &str, locket: &str, host: &str) -> String {
    format!("{project}-{locket}-{host}")
}

/// Returns the request body that creates the staging bucket `name` of `host` in `region`, in
/// `locket`. The bucket is labelled with the locket's id and the host, its objects are
/// accessible only through IAM, and deleted objects are not retained.
pub(crate) fn staging_bucket(locket: &Locket, host: &str, name: &str, region: &str) -> NewBucket {
    NewBucket {
        name: name.to_owned(),
        location: region.to_owned(),
        storage_class: None,
        labels: BTreeMap::from([(LOCKET, locket.label()), (HOST, host.to_owned())]),
        iam_configuration: private(),
        soft_delete_policy: Some(SoftDeletePolicy {
            retention_duration_seconds: "0".to_owned(),
        }),
    }
}

/// Returns the access of a bucket whose objects are accessible only through IAM.
pub(crate) fn private() -> IamConfiguration {
    IamConfiguration {
        uniform_bucket_level_access: Enabled { enabled: true },
        public_access_prevention: "enforced",
    }
}

/// Returns `import`, the import of a boot image for `architecture`, preceded by the deletion of
/// the existing image `existing` unless it is ready and for that architecture. Returns no step if
/// it is, as where an earlier creation imported it and then failed.
fn imported(existing: Option<&Image>, architecture: &str, import: Step) -> Vec<Step> {
    let reused = |image: &Image| {
        image.status.as_deref() == Some(READY)
            && image.architecture.as_deref() == Some(architecture)
    };
    match existing {
        Some(image) if reused(image) => Vec::new(),
        Some(image) => vec![Step::DeleteImage(image.name.clone()), import],
        None => vec![import],
    }
}

/// Returns the steps, in order, that make `change` in a project whose resources are `listed`.
///
/// First, what an instance needs is created where it does not exist: the network; and, if an
/// instance is created, its address, the staging bucket and the boot image unless the project has
/// it ready, so that an instance to replace runs until the new one can be created. Then the
/// locket's resources for the host that the change does not keep are deleted: the instance if it is
/// deleted or replaced; each snapshot schedule except that of an instance changed in place that
/// configures one, detached from its disk if the instance is kept; the firewall rule if no port is
/// configured; and each address in another region. Then the instance is created, or changed in
/// place: its machine type is changed between a stop and a start, it is started if it was stopped,
/// and its disk is grown. Then each image the locket labelled and the staging bucket are deleted,
/// the firewall rule is created or changed, and the snapshot schedule is created or changed and
/// attached. If the machine is deleted and no other instance of the locket remains, the network is
/// deleted last.
///
/// # Errors
///
/// Returns [`Error::Platform`] if an instance is created for a platform that Compute Engine does
/// not run.
pub(crate) fn steps(change: Changed<'_>, listed: &Listed, locket: &Locket) -> Result<Vec<Step>> {
    let (configured, host) = match change {
        Changed::Create(to) | Changed::Update(_, to) | Changed::Replace(_, to) => {
            (Some(to), to.host.as_str())
        }
        Changed::Delete(from) => (None, from.host()),
    };
    let (in_place, removed) = match change {
        Changed::Update(from, _) => (from.machine(), None),
        Changed::Replace(from, _) | Changed::Delete(from) => (None, from.machine()),
        Changed::Create(_) => (None, None),
    };
    let created = matches!(change, Changed::Create(_) | Changed::Replace(..));
    let stopped = in_place.is_some_and(|from| from.stopped);
    let in_place = in_place.map(|from| &from.settings);
    let to = configured.map(|configured| &configured.settings);
    let name = instance(&locket.name, host);
    let region = to.map(|to| to.zone.region());
    let snapshots = to.and_then(|to| to.snapshots);
    let disk = in_place.and_then(|existing| {
        (listed.disks.iter())
            .find(|disk| disk.name == name && last(&disk.zone) == existing.zone.as_str())
    });
    let policies = listed.policies.iter();
    let policies: Vec<&ResourcePolicy> = policies
        .filter(|policy| policy.name == name && locket.marks(policy.description.as_deref()))
        .collect();
    let keeps = |policy: &ResourcePolicy| {
        in_place.is_some() && snapshots.is_some() && Some(last(&policy.region)) == region
    };
    let addresses = listed.addresses.iter();
    let regions: Vec<&str> = addresses
        .filter(|address| address.name == name && locket.marks(address.description.as_deref()))
        .filter_map(|address| Some(last(address.region.as_deref()?)))
        .collect();
    let rule = (listed.firewalls.iter())
        .find(|rule| rule.name == name && locket.marks(rule.description.as_deref()));
    let opened = configured.and_then(|configured| firewall(configured, locket));
    let staging = staging(&listed.project, &locket.name, host);
    let staged =
        (listed.buckets.iter()).any(|bucket| staging_of(bucket, listed, locket) == Some(host));
    let labelled: Vec<&Image> = (listed.images.iter())
        .filter(|image| locket.labels(&image.labels))
        .collect();
    let boot = boot(&locket.name, host);
    let existing_boot = labelled.iter().copied().find(|image| image.name == boot);
    let mut steps = Vec::new();

    let network_exists = (listed.networks.iter())
        .any(|network| network.name == locket.name && locket.marks(network.description.as_deref()));
    if configured.is_some() && !network_exists {
        steps.push(Step::MakeNetwork(auto_network(locket)));
    }
    if let (Some(configured), Some(to)) = (configured.filter(|_| created), to) {
        let region = to.zone.region();
        if !regions.contains(&region) {
            steps.push(Step::Reserve {
                region: region.to_owned(),
                address: reservation(locket, host),
            });
        }
        if !staged {
            steps.push(Step::MakeBucket(staging_bucket(
                locket, host, &staging, region,
            )));
        }
        let architecture = architecture(configured.platform)?;
        steps.extend(imported(
            existing_boot,
            architecture,
            Step::ImportBoot {
                name: boot.clone(),
                bucket: staging.clone(),
                architecture,
            },
        ));
    }
    if let Some(removed) = removed {
        steps.push(Step::DeleteInstance {
            zone: removed.settings.zone.clone(),
            name: name.clone(),
        });
    }
    for policy in policies.iter().filter(|policy| !keeps(policy)) {
        let path = path(&policy.self_link).to_owned();
        if let Some((existing, disk)) = in_place.zip(disk.filter(|disk| attached(disk, policy))) {
            steps.push(Step::Detach {
                zone: existing.zone.clone(),
                disk: disk.name.clone(),
                policy: path.clone(),
            });
        }
        steps.push(Step::DeleteSchedule(path));
    }
    if rule.is_some() && opened.is_none() {
        steps.push(Step::DeleteRule(name.clone()));
    }
    for at in regions.iter().filter(|at| Some(**at) != region) {
        steps.push(Step::Release {
            region: (*at).to_owned(),
            name: name.clone(),
        });
    }

    if let Some(configured) = configured.filter(|_| created) {
        steps.push(Step::Insert {
            name: name.clone(),
            machine: configured.clone(),
            boot: boot.clone(),
        });
    }
    if let (Some(from), Some(to)) = (in_place, to) {
        let zone = &to.zone;
        let retyped = from.machine_type != to.machine_type;
        if retyped && !stopped {
            steps.push(Step::Stop {
                zone: zone.clone(),
                name: name.clone(),
            });
        }
        if retyped {
            steps.push(Step::SetMachineType {
                zone: zone.clone(),
                name: name.clone(),
                machine_type: to.machine_type.clone(),
            });
        }
        if retyped || stopped {
            steps.push(Step::Start {
                zone: zone.clone(),
                name: name.clone(),
            });
        }
        if let Some(gib) = to.disk_gib().filter(|_| from.disk != to.disk) {
            steps.push(Step::Resize {
                zone: zone.clone(),
                name: name.clone(),
                gib,
            });
        }
    }

    let staged_images = created.then_some(boot);
    let images: BTreeSet<String> = (labelled.iter().map(|image| image.name.clone()))
        .chain(staged_images)
        .collect();
    steps.extend(images.into_iter().map(Step::DeleteImage));
    if created || staged {
        steps.push(Step::Unstage { bucket: staging });
    }
    let ports = configured.map(|configured| sorted(&configured.ports));
    match (rule, opened) {
        (None, Some(rule)) => steps.push(Step::MakeRule(rule)),
        (Some(existing), Some(rule)) if Some(admitted(Some(existing))) != ports => {
            steps.push(Step::ChangeRule {
                name: name.clone(),
                rule,
            });
        }
        _ => {}
    }
    if let (Some(to), Some(snapshots)) = (to, snapshots) {
        let policy = policy(&locket.name, host, &to.zone);
        let existing = policies.iter().copied().find(|policy| keeps(policy));
        match existing {
            Some(existing) if existing_schedule(existing) == Some(snapshots) => {}
            Some(_) => steps.push(Step::ChangeSchedule {
                policy: policy.clone(),
                schedule: reschedule(snapshots),
            }),
            None => steps.push(Step::MakeSchedule {
                region: to.zone.region().to_owned(),
                policy: schedule(locket, host, snapshots),
            }),
        }
        if !existing.is_some_and(|existing| disk.is_some_and(|disk| attached(disk, existing))) {
            steps.push(Step::Attach {
                zone: to.zone.clone(),
                disk: name.clone(),
                policy,
            });
        }
    }

    let others = (listed.instances.iter())
        .any(|instance| locket.labels(&instance.labels) && instance.name != name);
    if configured.is_none() && !others && network_exists {
        steps.push(Step::DeleteNetwork(locket.name.clone()));
    }
    Ok(steps)
}

/// Returns the name shared by the instance, boot disk, firewall rule, address and snapshot
/// schedule of `host` in the locket `locket`: `<locket>-<host>`.
pub(crate) fn instance(locket: &str, host: &str) -> String {
    format!("{locket}-{host}")
}

/// Returns the path of the network of the locket `locket`, relative to its project:
/// `global/networks/<locket>`.
pub(crate) fn network(locket: &str) -> String {
    format!("global/networks/{locket}")
}

/// Returns the request body that creates the network of `locket`: in auto mode, which creates a
/// subnet in each region, with an MTU of [`MTU`], and the locket's owner text as its description.
pub(crate) fn auto_network(locket: &Locket) -> NewNetwork {
    NewNetwork {
        name: locket.name.clone(),
        description: locket.owner(),
        auto_create_subnetworks: true,
        mtu: MTU,
    }
}

/// Returns the name of the image that `host`'s boot disk is created from:
/// `<locket>-<host>-boot`.
pub(crate) fn boot(locket: &str, host: &str) -> String {
    format!("{locket}-{host}-boot")
}

/// Returns Compute Engine's name for the architecture of `platform`.
///
/// # Errors
///
/// Returns [`Error::Platform`] for a platform that Compute Engine does not run.
pub(crate) fn architecture(platform: Platform) -> Result<&'static str> {
    match platform {
        Platform::Aarch64Linux => Ok("ARM64"),
        Platform::X8664Linux => Ok("X86_64"),
        Platform::Aarch64Darwin => Err(Error::Platform(platform)),
    }
}

/// Returns the disk type of a disk of `machine_type`: Hyperdisk Balanced for a series of
/// [`HYPERDISK`], and otherwise balanced Persistent Disk.
pub(crate) fn disk_type(machine_type: &str) -> &'static str {
    let series = machine_type.split('-').next().unwrap_or_default();
    if HYPERDISK.contains(&series) {
        "hyperdisk-balanced"
    } else {
        "pd-balanced"
    }
}

/// Returns the last segment of `link`, a Compute Engine URL or a bare name.
pub(crate) fn last(link: &str) -> &str {
    link.rsplit('/').next().unwrap_or(link)
}

/// Returns the path of a resource policy relative to its project,
/// `regions/<region>/resourcePolicies/<name>`, from a link to it.
fn path(link: &str) -> &str {
    link.find("regions/").map_or(link, |start| &link[start..])
}

/// Returns the configured `machine` with its settings parsed, checking that its platform is one
/// Compute Engine runs.
///
/// # Errors
///
/// Returns [`Error::Platform`] for a platform that Compute Engine does not run, and
/// [`Error::Infrastructure`] naming the machine for settings that [`Settings`] does not accept.
pub(crate) fn configured(machine: &machines::Machine) -> Result<Machine> {
    architecture(machine.platform)?;
    let what = format!("machine `{}`", machine.host);
    Ok(Machine {
        host: machine.host.clone(),
        platform: machine.platform,
        settings: infrastructure::settings(&what, &machine.settings)?,
        ports: machine.ports.clone(),
        staged: false,
        stopped: false,
    })
}

/// Returns `ports` with each protocol's ports sorted and deduplicated.
fn sorted(ports: &Ports) -> Ports {
    let each = |ports: &[u16]| {
        let mut ports = ports.to_vec();
        ports.sort_unstable();
        ports.dedup();
        ports
    };
    Ports {
        tcp: each(&ports.tcp),
        udp: each(&ports.udp),
    }
}

/// Returns the single TCP and UDP ports that `firewall` admits, or no ports if there is no rule.
fn admitted(firewall: Option<&Firewall>) -> Ports {
    let of = |protocol: &str| {
        let allowed = firewall
            .iter()
            .flat_map(|firewall| &firewall.allowed)
            .filter(|allowed| allowed.protocol == protocol);
        allowed
            .flat_map(|allowed| allowed.ports.iter().filter_map(|port| port.parse().ok()))
            .collect()
    };
    sorted(&Ports {
        tcp: of("tcp"),
        udp: of("udp"),
    })
}

/// Returns the request body of the firewall rule on the locket's network that admits the ports of
/// `machine` from any address, or `None` if the machine has no ports.
pub(crate) fn firewall(machine: &Machine, locket: &Locket) -> Option<NewFirewall> {
    let ports = sorted(&machine.ports);
    let allowed: Vec<Allowed> = [("tcp", &ports.tcp), ("udp", &ports.udp)]
        .into_iter()
        .filter(|(_, ports)| !ports.is_empty())
        .map(|(protocol, ports)| Allowed {
            protocol: protocol.to_owned(),
            ports: ports.iter().map(u16::to_string).collect(),
        })
        .collect();
    let name = instance(&locket.name, &machine.host);
    (!allowed.is_empty()).then(|| NewFirewall {
        name: name.clone(),
        description: locket.owner(),
        network: network(&locket.name),
        direction: "INGRESS",
        source_ranges: vec!["0.0.0.0/0"],
        target_tags: vec![name],
        allowed,
    })
}

/// Returns whether `policy` is attached to `disk`.
pub(crate) fn attached(disk: &Disk, policy: &ResourcePolicy) -> bool {
    let link = path(&policy.self_link);
    disk.resource_policies
        .iter()
        .any(|existing| path(existing) == link)
}

/// Returns the request body that reserves the external address of `host` in `locket`.
pub(crate) fn reservation(locket: &Locket, host: &str) -> NewAddress {
    NewAddress {
        name: instance(&locket.name, host),
        description: locket.owner(),
        address_type: "EXTERNAL",
        network_tier: "PREMIUM",
    }
}

/// Returns the path of the snapshot schedule of `host` in the region of `zone`, in the locket
/// `locket`, in the form used by a disk's request to attach or detach it.
pub(crate) fn policy(locket: &str, host: &str, zone: &Zone) -> String {
    format!(
        "regions/{}/resourcePolicies/{}",
        zone.region(),
        instance(locket, host)
    )
}

/// Returns the cycle and retention of `schedule` as a resource policy's
/// `snapshotSchedulePolicy`, without labels. The cycle is daily for a schedule of one day, and
/// hourly otherwise.
fn cycle(schedule: Schedule) -> SchedulePolicy {
    let cycle = match schedule.hours() {
        24 => Every::DailySchedule {
            days_in_cycle: 1,
            start_time: START,
        },
        hours => Every::HourlySchedule {
            hours_in_cycle: hours,
            start_time: START,
        },
    };
    SchedulePolicy {
        schedule: cycle,
        retention_policy: RetentionPolicy {
            max_retention_days: schedule.days(),
            on_source_disk_delete: "APPLY_RETENTION_POLICY",
        },
        snapshot_properties: None,
    }
}

/// Returns the request body that creates the snapshot schedule `schedule` of `host` in `locket`.
/// Its description is the locket's owner text, and its snapshots are labelled with the locket's
/// id and the host.
pub(crate) fn schedule(locket: &Locket, host: &str, schedule: Schedule) -> NewPolicy {
    let labels = BTreeMap::from([(LOCKET, locket.label()), (HOST, host.to_owned())]);
    NewPolicy {
        name: instance(&locket.name, host),
        description: locket.owner(),
        snapshot_schedule_policy: SchedulePolicy {
            snapshot_properties: Some(SnapshotProperties { labels }),
            ..cycle(schedule)
        },
    }
}

/// Returns the request body that changes a snapshot schedule's cycle and retention to `schedule`.
pub(crate) fn reschedule(schedule: Schedule) -> Reschedule {
    Reschedule {
        snapshot_schedule_policy: cycle(schedule),
    }
}

/// Returns the schedule configured in `policy`, if its cycle is a whole number of hours that
/// divides a day, or a day, and it keeps each snapshot for a whole number of days.
pub(crate) fn existing_schedule(policy: &ResourcePolicy) -> Option<Schedule> {
    let snapshot = policy.snapshot_schedule_policy.as_ref()?;
    let cycle = snapshot.schedule.as_ref()?;
    let hourly = cycle
        .hourly_schedule
        .as_ref()
        .and_then(|cycle| cycle.hours_in_cycle);
    let daily = (cycle.daily_schedule.as_ref())
        .and_then(|cycle| cycle.days_in_cycle)
        .map(|days| days.saturating_mul(24));
    let hours = hourly.or(daily)?;
    let days = snapshot.retention_policy.as_ref()?.max_retention_days?;
    let every = SignedDuration::from_hours(hours);
    let keep = SignedDuration::from_hours(days.saturating_mul(24));
    Schedule::new(every, keep).ok()
}

/// Returns the machine that `instance` represents, if `locket` created it. The machine has the
/// ports that the locket's rule in `listed` admits for it, and the locket's snapshot schedule
/// attached to its boot disk.
pub(crate) fn machine(instance: &Instance, locket: &Locket, listed: &Listed) -> Option<Machine> {
    if !locket.labels(&instance.labels) {
        return None;
    }
    let host = instance.labels.get(HOST)?.clone();
    let platform = match instance.labels.get(PLATFORM)?.as_str() {
        "aarch64-linux" => Platform::Aarch64Linux,
        "x86_64-linux" => Platform::X8664Linux,
        _ => return None,
    };
    let zone = last(&instance.zone);
    let boot = instance.disks.iter().find(|disk| disk.boot);
    let disk = boot
        .and_then(|boot| boot.source.as_deref())
        .and_then(|source| {
            (listed.disks.iter()).find(|disk| disk.name == last(source) && last(&disk.zone) == zone)
        });
    let snapshots = disk.and_then(|disk| {
        let mut policies = listed.policies.iter().filter(|policy| {
            policy.name == instance.name
                && locket.marks(policy.description.as_deref())
                && attached(disk, policy)
        });
        policies.find_map(existing_schedule)
    });
    let settings = Settings {
        zone: zone.parse().ok()?,
        machine_type: last(&instance.machine_type).to_owned(),
        disk: boot
            .and_then(|boot| boot.disk_size_gb.as_deref()?.parse().ok())
            .map(ByteSize::gib),
        snapshots,
    };
    let firewall = listed.firewalls.iter().find(|firewall| {
        firewall.name == instance.name && locket.marks(firewall.description.as_deref())
    });
    let staged = staged(&host, listed, locket);
    Some(Machine {
        host,
        platform,
        settings,
        ports: admitted(firewall),
        staged,
        stopped: instance.status == STOPPED,
    })
}

/// Returns whether the project in `listed` has the boot image or the staging bucket of `host`
/// that `locket` created.
fn staged(host: &str, listed: &Listed, locket: &Locket) -> bool {
    let boot = boot(&locket.name, host);
    let image =
        (listed.images.iter()).any(|image| image.name == boot && locket.labels(&image.labels));
    image || (listed.buckets.iter()).any(|bucket| staging_of(bucket, listed, locket) == Some(host))
}

/// Returns the host whose staging bucket `bucket` is, if it is one that `locket` created in the
/// project of `listed`: labelled with the locket and the host, and named for them ([`staging`]).
/// A bucket of a host's services has no host label ([`bucket::configured`]).
///
/// [`bucket::configured`]: crate::bucket::configured
fn staging_of<'b>(bucket: &'b Bucket, listed: &Listed, locket: &Locket) -> Option<&'b str> {
    let host = bucket.labels.get(HOST)?;
    let named = bucket.name == staging(&listed.project, &locket.name, host);
    (named && locket.labels(&bucket.labels)).then_some(host.as_str())
}

/// Returns each machine in `listed` that `locket` created, as it exists in the project.
pub(crate) fn machines(listed: &Listed, locket: &Locket) -> Vec<Machine> {
    let instances = listed.instances.iter();
    instances
        .filter_map(|instance| machine(instance, locket, listed))
        .collect()
}

/// Returns what remains in `listed` of each machine of `locket` whose instance is gone: its
/// address, firewall rule and snapshot schedule, each of the locket's and named as its instance
/// is ([`instance`]); its staging bucket ([`staging_of`]); and its boot image ([`boot`]).
pub(crate) fn remains(listed: &Listed, locket: &Locket) -> Vec<Remains> {
    let prefix = format!("{}-", locket.name);
    let named = |name: &str, description: Option<&str>| {
        let host = name.strip_prefix(&prefix)?;
        locket.marks(description).then(|| host.to_owned())
    };
    let addresses = (listed.addresses.iter()).filter_map(|address| {
        let host = named(&address.name, address.description.as_deref())?;
        Some((host, "address"))
    });
    let rules = (listed.firewalls.iter()).filter_map(|rule| {
        let host = named(&rule.name, rule.description.as_deref())?;
        Some((host, "firewall rule"))
    });
    let policies = (listed.policies.iter()).filter_map(|policy| {
        let host = named(&policy.name, policy.description.as_deref())?;
        Some((host, "snapshot schedule"))
    });
    let buckets = (listed.buckets.iter()).filter_map(|bucket| {
        let host = staging_of(bucket, listed, locket)?;
        Some((host.to_owned(), "staging bucket"))
    });
    let images = (listed.images.iter()).filter_map(|image| {
        let host = image.name.strip_prefix(&prefix)?.strip_suffix("-boot")?;
        locket
            .labels(&image.labels)
            .then(|| (host.to_owned(), "boot image"))
    });
    let running: BTreeSet<&String> = (listed.instances.iter())
        .filter(|instance| locket.labels(&instance.labels))
        .filter_map(|instance| instance.labels.get(HOST))
        .collect();
    let found = addresses
        .chain(rules)
        .chain(policies)
        .chain(buckets)
        .chain(images);
    let mut remains: BTreeMap<String, BTreeSet<&'static str>> = BTreeMap::new();
    for (host, resource) in found.filter(|(host, _)| !running.contains(host)) {
        remains.entry(host).or_default().insert(resource);
    }
    let remains = remains.into_iter();
    remains
        .map(|(host, resources)| Remains { host, resources })
        .collect()
}

/// Returns each machine in `listed` that `locket` created, with the addresses the project
/// assigned to it.
pub(crate) fn addressed(listed: &Listed, locket: &Locket) -> Vec<machines::Existing> {
    let instances = listed.instances.iter();
    let ours = instances.filter(|instance| locket.labels(&instance.labels));
    ours.filter_map(|instance| {
        Some(machines::Existing {
            host: instance.labels.get(HOST)?.clone(),
            external: external(instance),
            internal: internal(instance),
        })
    })
    .collect()
}

/// Returns the external IPv4 and IPv6 addresses of `instance`.
pub(crate) fn external(instance: &Instance) -> Vec<String> {
    let interfaces = &instance.network_interfaces;
    let external = interfaces.iter().flat_map(|interface| {
        let v4 = interface
            .access_configs
            .iter()
            .filter_map(|config| config.nat_ip.clone());
        let v6 = interface
            .ipv6_access_configs
            .iter()
            .filter_map(|config| config.external_ipv6.clone());
        v4.chain(v6)
    });
    external.collect()
}

/// Returns the internal address of `instance`: that of its first network interface that has one.
pub(crate) fn internal(instance: &Instance) -> Option<String> {
    (instance.network_interfaces.iter()).find_map(|interface| interface.network_ip.clone())
}

/// Returns whether changing `from` to `to` replaces the instance, that is, whether the zone or
/// the platform differs.
///
/// # Errors
///
/// Returns the errors of [`in_place`] for a machine that changes in place.
pub(crate) fn replaced(from: &Machine, to: &Machine) -> Result<bool> {
    if from.settings.zone != to.settings.zone || from.platform != to.platform {
        return Ok(true);
    }
    in_place(from, to)?;
    Ok(false)
}

/// Returns `machine` as a plan shows it: the kind `machine`, its host, and a state consisting of
/// its platform, its settings in their canonical form, its sorted ports, `staged` if the
/// project still has what its creation staged, and `stopped` if its instance is stopped.
pub(crate) fn resource(machine: &Machine) -> Resource {
    let table = infrastructure::written(&machine.settings);
    let mut state = format!("{} {table}", machine.platform);
    let ports = sorted(&machine.ports);
    for (protocol, ports) in [("tcp", &ports.tcp), ("udp", &ports.udp)] {
        if !ports.is_empty() {
            let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
            state.push_str(&format!(" {protocol} {}", ports.join(",")));
        }
    }
    if machine.staged {
        state.push_str(" staged");
    }
    if machine.stopped {
        state.push_str(" stopped");
    }
    Resource {
        kind: KIND.to_owned(),
        name: machine.host.clone(),
        state,
    }
}

/// Returns `existing`, a machine that exists in the project, in the form of `configured`: without a
/// disk size if `configured` has none.
pub(crate) fn as_configured(existing: &Machine, configured: &Machine) -> Machine {
    let mut existing = existing.clone();
    if configured.settings.disk.is_none() {
        existing.settings.disk = None;
    }
    existing
}

/// Returns the things of the project in `listed` that a plan of `configured` compares: each
/// machine of `locket` with its instance, and what remains of each machine that `configured`
/// does not configure, each owned; and, unowned, what the project has with the names of each
/// configured machine that `locket` did not create ([`foreign`]).
pub(crate) fn found(
    configured: &[Machine],
    listed: &Listed,
    locket: &Locket,
) -> Vec<Found<Compared>> {
    let hosts: BTreeSet<&str> = configured
        .iter()
        .map(|machine| machine.host.as_str())
        .collect();
    let existing = machines(listed, locket).into_iter().map(Compared::Machine);
    let remains = remains(listed, locket).into_iter();
    let remains = remains.filter(|remains| !hosts.contains(remains.host.as_str()));
    let owned = existing
        .chain(remains.map(Compared::Remains))
        .map(Found::owned);
    let foreign = configured.iter().filter_map(|machine| {
        let foreign = foreign(&machine.host, listed, locket)?;
        Some(Found {
            thing: Compared::Foreign(foreign),
            owned: false,
        })
    });
    owned.chain(foreign).collect()
}

/// Returns what the project in `listed` has with the names of the machine of `host` that
/// `locket` did not create, or `None` if it has nothing: the locket's network, `<locket>`, and
/// the machine's instance, address, snapshot schedule and firewall rule, `<locket>-<host>`.
fn foreign(host: &str, listed: &Listed, locket: &Locket) -> Option<Foreign> {
    let name = instance(&locket.name, host);
    let theirs =
        |named: &str, description: Option<&str>| named == name && !locket.marks(description);
    let network = (listed.networks.iter()).any(|network| {
        network.name == locket.name && !locket.marks(network.description.as_deref())
    });
    let instance = (listed.instances.iter())
        .any(|instance| instance.name == name && !locket.labels(&instance.labels));
    let address = (listed.addresses.iter())
        .any(|address| theirs(&address.name, address.description.as_deref()));
    let policy =
        (listed.policies.iter()).any(|policy| theirs(&policy.name, policy.description.as_deref()));
    let rule =
        (listed.firewalls.iter()).any(|rule| theirs(&rule.name, rule.description.as_deref()));
    let resources = [
        (network, "network", &locket.name),
        (instance, "instance", &name),
        (address, "address", &name),
        (policy, "snapshot schedule", &name),
        (rule, "firewall rule", &name),
    ];
    let resources: Vec<String> = (resources.into_iter())
        .filter(|(found, _, _)| *found)
        .map(|(_, kind, name)| format!("{kind} `{name}`"))
        .collect();
    (!resources.is_empty()).then(|| Foreign {
        host: host.to_owned(),
        resources,
    })
}

/// Checks that the machine `from`, as the project has it, can change in place to `to`, as
/// configured: its disk does not shrink, and its new machine type takes the type of boot disk it
/// has ([`disk_type`]), which Compute Engine requires to set it.
///
/// # Errors
///
/// Returns [`Error::Shrink`] if the disk would shrink, and [`Error::Retype`] if the machine type
/// takes another type of boot disk.
fn in_place(from: &Machine, to: &Machine) -> Result<()> {
    let (had, has) = (&from.settings, &to.settings);
    if let (Some(existing), Some(configured)) = (had.disk, has.disk)
        && configured < existing
    {
        return Err(Error::Shrink {
            host: to.host.clone(),
            from: existing,
            to: configured,
        });
    }
    let (disk, taken) = (disk_type(&had.machine_type), disk_type(&has.machine_type));
    if disk != taken {
        return Err(Error::Retype {
            host: to.host.clone(),
            from: had.machine_type.clone(),
            to: has.machine_type.clone(),
            disk,
            taken,
        });
    }
    Ok(())
}

/// Returns the body of the creation of the instance of `machine`, in `locket` and on its network,
/// with its boot disk created from the image `boot` in `project`, and its external address
/// `address`.
pub(crate) fn insert(
    machine: &Machine,
    locket: &Locket,
    project: &str,
    boot: &str,
    address: &str,
) -> Value {
    let settings = &machine.settings;
    let (zone, machine_type) = (settings.zone.as_str(), settings.machine_type.as_str());
    let disk_type = disk_type(machine_type);
    let disk_type = format!("zones/{zone}/diskTypes/{disk_type}");
    let name = instance(&locket.name, &machine.host);
    let mut boot = json!({
        "diskName": name,
        "diskType": disk_type,
        "sourceImage": format!("projects/{project}/global/images/{boot}"),
    });
    if let Some(size) = settings.disk_gib() {
        boot["diskSizeGb"] = json!(size.to_string());
    }
    let platform = machine.platform.to_string();
    json!({
        "name": name,
        "machineType": format!("zones/{zone}/machineTypes/{machine_type}"),
        "labels": { LOCKET: locket.label(), HOST: machine.host, PLATFORM: platform },
        "tags": { "items": [name] },
        "disks": [
            { "boot": true, "autoDelete": true, "initializeParams": boot },
        ],
        "networkInterfaces": [{
            "network": network(&locket.name),
            "nicType": "GVNIC",
            "accessConfigs": [{
                "name": "external",
                "type": "ONE_TO_ONE_NAT",
                "natIP": address,
                "networkTier": "PREMIUM",
            }],
        }],
        "shieldedInstanceConfig": { "enableSecureBoot": false },
    })
}

#[cfg(test)]
mod tests {
    use std::{assert_matches, slice};

    use locket::schema::identity::{Root, Seed};
    use serde::de::DeserializeOwned;

    use super::*;

    /// The project of each listing.
    const PROJECT: &str = "acme";

    /// The host of the declared machine.
    const FORGE: &str = "forge";

    /// The name of the machine's instance, disk, address, rule and schedule: `<locket>-<host>`.
    const NAME: &str = "test-forge";

    /// The name of the machine's staging bucket: `<project>-<locket>-<host>`.
    const STAGING: &str = "acme-test-forge";

    /// The name of the image of the machine's boot disk: `<locket>-<host>-boot`.
    const BOOT: &str = "test-forge-boot";

    /// The path of the machine's snapshot schedule in `us-central1`.
    const POLICY: &str = "regions/us-central1/resourcePolicies/test-forge";

    /// The project's link in Compute Engine's API, which is the prefix of each listed link.
    const LINK: &str = "https://www.googleapis.com/compute/v1/projects/acme";

    /// A machine in `us-central1-a`, snapshotted daily.
    const DAILY: &str = r#"{"zone":"us-central1-a","machine-type":"c4a-standard-1","snapshots":{"every":"1d","keep":"14d"}}"#;

    /// A machine in `us-central1-a`, not snapshotted.
    const PLAIN: &str = r#"{"zone":"us-central1-a","machine-type":"c4a-standard-1"}"#;

    /// Returns the locket `test`.
    fn locket() -> Locket {
        let root = Seed::<Root>::from_hex(&"11".repeat(32)).expect("64 hex characters");
        let name = "test".parse().expect("a locket's name");
        Locket {
            name: "test".to_owned(),
            id: root.child(&name).id(),
        }
    }

    /// Returns the `aarch64-linux` machine of `forge` with the settings `settings`, admitting TCP
    /// port 22.
    fn forge(settings: &str) -> Machine {
        let machine = machines::Machine {
            host: FORGE.to_owned(),
            platform: Platform::Aarch64Linux,
            settings: settings.to_owned(),
            ports: Ports {
                tcp: vec![22],
                udp: Vec::new(),
            },
        };
        configured(&machine).expect("valid settings")
    }

    /// Returns `value` parsed as the API type `T`.
    fn wire<T: DeserializeOwned>(value: Value) -> T {
        serde_json::from_value(value).expect("a listed object")
    }

    /// Returns the JSON of the request body `body`.
    fn value(body: impl serde::Serialize) -> Value {
        serde_json::to_value(body).expect("a request body is JSON")
    }

    /// Returns the zone `zone`.
    fn zone(zone: &str) -> Zone {
        zone.parse().expect("a zone")
    }

    /// Returns the image `name` for ARM64, labelled by the locket, with the status `status`.
    fn labelled(name: &str, status: &str) -> Image {
        let labels = json!({ LOCKET: locket().label() });
        let image =
            json!({ "name": name, "labels": labels, "status": status, "architecture": "ARM64" });
        wire(image)
    }

    /// Returns the resources a project contains once `machine` is created in it: the locket's
    /// network, and the machine's address, instance, boot disk, firewall rule and snapshot
    /// schedule, each as configured by the request body that created it.
    fn created(machine: &Machine) -> Listed {
        let locket = locket();
        let settings = &machine.settings;
        let (zone, region) = (settings.zone.as_str(), settings.zone.region());
        let path = policy(&locket.name, FORGE, &settings.zone);
        let policies: Vec<ResourcePolicy> = (settings.snapshots.into_iter())
            .map(|snapshots| {
                let mut policy = value(schedule(&locket, FORGE, snapshots));
                policy["region"] = json!(format!("{LINK}/regions/{region}"));
                policy["selfLink"] = json!(format!("{LINK}/{path}"));
                wire(policy)
            })
            .collect();
        let attached: Vec<&str> = (policies.iter())
            .map(|policy| policy.self_link.as_str())
            .collect();
        let mut address = value(reservation(&locket, FORGE));
        address["address"] = json!("203.0.113.7");
        address["region"] = json!(format!("{LINK}/regions/{region}"));
        let machine_type = format!("{LINK}/zones/{zone}/machineTypes/{}", settings.machine_type);
        let labels = json!({
            LOCKET: locket.label(),
            HOST: FORGE,
            PLATFORM: machine.platform.to_string(),
        });
        let boot = json!({
            "boot": true,
            "source": format!("{LINK}/zones/{zone}/disks/{NAME}"),
            "diskSizeGb": settings.disk_gib().unwrap_or(10).to_string(),
        });
        Listed {
            project: PROJECT.to_owned(),
            instances: vec![wire(json!({
                "name": NAME,
                "zone": format!("{LINK}/zones/{zone}"),
                "machineType": machine_type,
                "labels": labels,
                "disks": [boot],
            }))],
            firewalls: (firewall(machine, &locket).into_iter())
                .map(|rule| wire(value(rule)))
                .collect(),
            addresses: vec![wire(address)],
            disks: vec![wire(json!({
                "name": NAME,
                "zone": format!("{LINK}/zones/{zone}"),
                "resourcePolicies": attached,
            }))],
            policies,
            networks: vec![wire(value(auto_network(&locket)))],
            images: Vec::new(),
            buckets: Vec::new(),
        }
    }

    /// Returns the steps of the change that a plan makes to the machine of `forge` in `listed`,
    /// toward `configured`: a creation where the project has no instance of it, a replacement or
    /// an update where it has, and a deletion of the machine, or of what remains of it, where it
    /// is not configured.
    fn planned(configured: Option<&Machine>, listed: &Listed) -> Result<Vec<Step>> {
        let locket = locket();
        let machines: Vec<Machine> = configured.into_iter().cloned().collect();
        let found = found(&machines, listed, &locket).into_iter();
        let mut existing = found.filter(|found| found.owned && found.thing.host() == FORGE);
        let existing = existing
            .next()
            .map(|found| match (found.thing, configured) {
                (Compared::Machine(existing), Some(configured)) => {
                    Compared::Machine(as_configured(&existing, configured))
                }
                (existing, _) => existing,
            });
        let change = match (&existing, configured) {
            (None, Some(to)) => Changed::Create(to),
            (Some(from), Some(to)) => match from.machine() {
                Some(machine) if replaced(machine, to)? => Changed::Replace(from, to),
                _ => Changed::Update(from, to),
            },
            (Some(from), None) => Changed::Delete(from),
            (None, None) => return Ok(Vec::new()),
        };
        steps(change, listed, &locket)
    }

    /// Returns the step that imports the machine's boot image through its staging bucket.
    fn import_boot() -> Step {
        Step::ImportBoot {
            name: BOOT.to_owned(),
            bucket: STAGING.to_owned(),
            architecture: "ARM64",
        }
    }

    /// Returns the steps that create the instance of a machine configured with `settings` in a
    /// project that has its network and address: its staging bucket, then `boot`, then its
    /// instance, then the deletion of each image of `deleted` and of the staging bucket.
    fn instance_created(settings: &str, boot: Vec<Step>, deleted: &[&str]) -> Vec<Step> {
        let bucket = staging_bucket(&locket(), FORGE, STAGING, "us-central1");
        let insert = Step::Insert {
            name: NAME.to_owned(),
            machine: forge(settings),
            boot: BOOT.to_owned(),
        };
        let deleted = deleted
            .iter()
            .map(|image| Step::DeleteImage((*image).to_owned()));
        let unstaged = deleted.chain([Step::Unstage {
            bucket: STAGING.to_owned(),
        }]);
        let creating = [vec![Step::MakeBucket(bucket)], boot, vec![insert]];
        creating.concat().into_iter().chain(unstaged).collect()
    }

    /// Returns the steps that create and attach the daily snapshot schedule of the machine in
    /// `zone`.
    fn scheduled_daily(zone: &str) -> Vec<Step> {
        let settings = forge(DAILY).settings;
        let snapshots = settings.snapshots.expect("a schedule");
        vec![
            Step::MakeSchedule {
                region: "us-central1".to_owned(),
                policy: schedule(&locket(), FORGE, snapshots),
            },
            Step::Attach {
                zone: self::zone(zone),
                disk: NAME.to_owned(),
                policy: POLICY.to_owned(),
            },
        ]
    }

    #[test]
    fn a_machine_is_created_network_address_images_instance_rule_then_schedule() {
        let (locket, machine) = (locket(), forge(DAILY));
        let listed = Listed {
            project: PROJECT.to_owned(),
            ..Listed::default()
        };
        let prepared = [
            Step::MakeNetwork(auto_network(&locket)),
            Step::Reserve {
                region: "us-central1".to_owned(),
                address: reservation(&locket, FORGE),
            },
        ];
        let rule = Step::MakeRule(firewall(&machine, &locket).expect("a port"));
        let expected = [
            prepared.to_vec(),
            instance_created(DAILY, vec![import_boot()], &[BOOT]),
            vec![rule],
            scheduled_daily("us-central1-a"),
        ];
        let steps = planned(Some(&machine), &listed);
        assert_eq!(steps.expect("the machine's steps"), expected.concat());
    }

    #[test]
    fn a_machine_half_created_is_finished_from_what_the_project_has() {
        let (locket, machine) = (locket(), forge(DAILY));
        let mut listed = created(&machine);
        listed.instances.clear();
        listed.disks.clear();
        listed.policies.clear();
        listed.firewalls.clear();
        let mut staging = value(staging_bucket(&locket, FORGE, STAGING, "us-central1"));
        staging["storageClass"] = json!("STANDARD");
        listed.buckets.push(wire(staging));
        listed.images.push(labelled(BOOT, READY));
        let insert = Step::Insert {
            name: NAME.to_owned(),
            machine: machine.clone(),
            boot: BOOT.to_owned(),
        };
        let finished = [
            insert,
            Step::DeleteImage(BOOT.to_owned()),
            Step::Unstage {
                bucket: STAGING.to_owned(),
            },
            Step::MakeRule(firewall(&machine, &locket).expect("a port")),
        ];
        let steps = planned(Some(&machine), &listed);
        let expected = [finished.to_vec(), scheduled_daily("us-central1-a")];
        assert_eq!(steps.expect("the machine's steps"), expected.concat());
    }

    #[test]
    fn a_machine_whose_staging_remains_is_changed_to_delete_it() {
        let (locket, machine) = (locket(), forge(PLAIN));
        let mut imaged = created(&machine);
        imaged.images.push(labelled(BOOT, READY));
        let mut bucketed = created(&machine);
        let mut staging = value(staging_bucket(&locket, FORGE, STAGING, "us-central1"));
        staging["storageClass"] = json!("STANDARD");
        bucketed.buckets.push(wire(staging));
        let unstage = Step::Unstage {
            bucket: STAGING.to_owned(),
        };
        let cases = [
            (imaged, Step::DeleteImage(BOOT.to_owned())),
            (bucketed, unstage),
        ];
        for (listed, step) in cases {
            let existing = machines(&listed, &locket);
            let existing = as_configured(&existing[0], &machine);
            let (shown, configured) = (resource(&existing), resource(&machine));
            assert_eq!(shown.state, format!("{} staged", configured.state));
            let steps = planned(Some(&machine), &listed);
            assert_eq!(steps.expect("the machine's steps"), vec![step]);
        }
    }

    #[test]
    fn a_machine_as_configured_takes_no_step() {
        for settings in [DAILY, PLAIN] {
            let machine = forge(settings);
            let steps = planned(Some(&machine), &created(&machine));
            assert_eq!(steps.expect("the machine's steps"), Vec::new());
        }
    }

    #[test]
    fn a_machine_type_changes_between_a_stop_and_a_start() {
        let listed = created(&forge(PLAIN));
        let larger = forge(&PLAIN.replace("c4a-standard-1", "c4a-standard-2"));
        let (zone, name) = (zone("us-central1-a"), NAME.to_owned());
        let retyped = vec![
            Step::Stop {
                zone: zone.clone(),
                name: name.clone(),
            },
            Step::SetMachineType {
                zone: zone.clone(),
                name: name.clone(),
                machine_type: "c4a-standard-2".to_owned(),
            },
            Step::Start { zone, name },
        ];
        let steps = planned(Some(&larger), &listed);
        assert_eq!(steps.expect("the machine's steps"), retyped);
    }

    // The change of a machine type that fails after the stop leaves the instance stopped, with
    // the type it had or the new one.
    #[test]
    fn a_stopped_machine_is_changed_to_start_it() {
        let machine = forge(PLAIN);
        let mut listed = created(&machine);
        listed.instances[0].status = STOPPED.to_owned();
        let existing = as_configured(&machines(&listed, &locket())[0], &machine);
        let (shown, configured) = (resource(&existing), resource(&machine));
        assert_eq!(shown.state, format!("{} stopped", configured.state));
        let (zone, name) = (zone("us-central1-a"), NAME.to_owned());
        let start = Step::Start {
            zone: zone.clone(),
            name: name.clone(),
        };
        let steps = planned(Some(&machine), &listed);
        assert_eq!(steps.expect("the machine's steps"), slice::from_ref(&start));
        let larger = forge(&PLAIN.replace("c4a-standard-1", "c4a-standard-2"));
        let machine_type = "c4a-standard-2".to_owned();
        let set = Step::SetMachineType {
            zone,
            name,
            machine_type,
        };
        let steps = planned(Some(&larger), &listed);
        assert_eq!(steps.expect("the machine's steps"), [set, start]);
    }

    /// Returns the machine of `forge` with a disk of `size`.
    fn disk(size: &str) -> Machine {
        forge(&PLAIN.replace('}', &format!(r#","disk":"{size}"}}"#)))
    }

    #[test]
    fn a_disk_grows_in_place() {
        let listed = created(&disk("50GiB"));
        let grown = planned(Some(&disk("100GiB")), &listed);
        let resize = Step::Resize {
            zone: zone("us-central1-a"),
            name: NAME.to_owned(),
            gib: 100,
        };
        assert_eq!(grown.expect("the machine's steps"), vec![resize]);
    }

    #[test]
    fn a_disk_that_would_shrink_is_refused_before_anything_changes() {
        let listed = created(&disk("50GiB"));
        let shrunk = planned(Some(&disk("20GiB")), &listed);
        let (from, to) = (ByteSize::gib(50), ByteSize::gib(20));
        assert_matches!(shrunk, Err(Error::Shrink { from: f, to: t, .. }) if (f, t) == (from, to));
    }

    // A C4A machine's boot disk is Hyperdisk, which a T2A machine cannot attach.
    #[test]
    fn a_machine_type_that_takes_another_boot_disk_is_refused_before_anything_changes() {
        let listed = created(&forge(PLAIN));
        let retyped = forge(&PLAIN.replace("c4a-standard-1", "t2a-standard-1"));
        assert_matches!(
            planned(Some(&retyped), &listed),
            Err(Error::Retype {
                disk: "hyperdisk-balanced",
                taken: "pd-balanced",
                ..
            })
        );
        let larger = forge(&PLAIN.replace("c4a-standard-1", "c4a-standard-2"));
        assert_matches!(planned(Some(&larger), &listed), Ok(_));
    }

    #[test]
    fn a_zone_change_deletes_the_instance_once_its_image_is_imported_and_keeps_a_regions_address() {
        let moved = DAILY.replace("us-central1-a", "us-central1-b");
        let deleted = vec![
            Step::DeleteInstance {
                zone: zone("us-central1-a"),
                name: NAME.to_owned(),
            },
            Step::DeleteSchedule(POLICY.to_owned()),
        ];
        let mut created_in = instance_created(&moved, vec![import_boot()], &[BOOT]);
        let inserted = created_in.split_off(2);
        let expected = [
            created_in,
            deleted,
            inserted,
            scheduled_daily("us-central1-b"),
        ];
        let listed = created(&forge(DAILY));
        let steps = planned(Some(&forge(&moved)), &listed);
        assert_eq!(steps.expect("the machine's steps"), expected.concat());
    }

    #[test]
    fn a_region_change_releases_the_address_and_reserves_one_in_the_new_region() {
        let locket = locket();
        let moved = PLAIN.replace("us-central1-a", "europe-west1-b");
        let moved_out = vec![
            Step::DeleteInstance {
                zone: zone("us-central1-a"),
                name: NAME.to_owned(),
            },
            Step::Release {
                region: "us-central1".to_owned(),
                name: NAME.to_owned(),
            },
        ];
        let reserved = Step::Reserve {
            region: "europe-west1".to_owned(),
            address: reservation(&locket, FORGE),
        };
        let mut created_in = instance_created(&moved, vec![import_boot()], &[BOOT]);
        created_in[0] = Step::MakeBucket(staging_bucket(&locket, FORGE, STAGING, "europe-west1"));
        let inserted = created_in.split_off(2);
        let listed = created(&forge(PLAIN));
        let steps = planned(Some(&forge(&moved)), &listed);
        assert_eq!(
            steps.expect("the machine's steps"),
            [vec![reserved], created_in, moved_out, inserted].concat()
        );
    }

    // A deletion that fails after it deletes the instance leaves the rest, as a creation that fails
    // before it creates the instance leaves what it made: a plan deletes what remains of a machine
    // that is not configured.
    #[test]
    fn what_remains_of_a_machine_whose_instance_is_gone_is_deleted() {
        let mut listed = created(&forge(DAILY));
        assert_eq!(remains(&listed, &locket()), []);
        listed.instances.clear();
        listed.disks.clear();
        let mut staging = value(staging_bucket(&locket(), FORGE, STAGING, "us-central1"));
        staging["storageClass"] = json!("STANDARD");
        listed.buckets.push(wire(staging));
        listed.images.push(labelled(BOOT, READY));
        let resources = [
            "address",
            "boot image",
            "firewall rule",
            "snapshot schedule",
            "staging bucket",
        ];
        let expected = Remains {
            host: FORGE.to_owned(),
            resources: resources.into(),
        };
        assert_eq!(remains(&listed, &locket()), [expected]);
        let deleted = [
            Step::DeleteSchedule(POLICY.to_owned()),
            Step::DeleteRule(NAME.to_owned()),
            Step::Release {
                region: "us-central1".to_owned(),
                name: NAME.to_owned(),
            },
            Step::DeleteImage(BOOT.to_owned()),
            Step::Unstage {
                bucket: STAGING.to_owned(),
            },
            Step::DeleteNetwork("test".to_owned()),
        ];
        let steps = planned(None, &listed);
        assert_eq!(steps.expect("the steps"), deleted);
    }

    #[test]
    fn a_bucket_of_a_hosts_services_is_no_staging_bucket() {
        let mut listed = created(&forge(PLAIN));
        let mut bucket = value(staging_bucket(&locket(), FORGE, STAGING, "us-central1"));
        bucket["labels"] = json!({ LOCKET: locket().label() });
        bucket["storageClass"] = json!("STANDARD");
        listed.buckets.push(wire(bucket));
        let machines = machines(&listed, &locket());
        assert!(machines.iter().all(|machine| !machine.staged));
        let deleted = planned(None, &listed).expect("the steps");
        let unstages = |step: &Step| matches!(step, Step::Unstage { .. });
        assert!(!deleted.iter().any(unstages));
        listed.instances.clear();
        let remains = remains(&listed, &locket());
        let staged = |remains: &Remains| remains.resources.contains("staging bucket");
        assert!(!remains.iter().any(staged));
    }

    #[test]
    fn a_deleted_machine_releases_its_address_and_the_last_takes_the_network() {
        let mut listed = created(&forge(DAILY));
        let deleted = vec![
            Step::DeleteInstance {
                zone: zone("us-central1-a"),
                name: NAME.to_owned(),
            },
            Step::DeleteSchedule(POLICY.to_owned()),
            Step::DeleteRule(NAME.to_owned()),
            Step::Release {
                region: "us-central1".to_owned(),
                name: NAME.to_owned(),
            },
        ];
        let last = Step::DeleteNetwork("test".to_owned());
        let steps = |listed: &Listed| planned(None, listed).expect("the steps");
        assert_eq!(steps(&listed), [deleted.clone(), vec![last]].concat());
        let mut other = listed.instances[0].clone();
        other.name = "test-other".to_owned();
        other.labels.insert(HOST.to_owned(), "other".to_owned());
        listed.instances.push(other);
        assert_eq!(steps(&listed), deleted);
    }

    #[test]
    fn nothing_the_locket_did_not_make_is_changed() {
        let machine = forge(DAILY);
        let ours = planned(None, &created(&machine)).expect("the machine's steps");
        let mut listed = created(&machine);
        let zone = format!("{LINK}/zones/us-central1-a");
        let machine_type = format!("{zone}/machineTypes/e2-small");
        let web = json!({ "name": "web", "zone": zone, "machineType": machine_type });
        listed.instances.push(wire(web));
        listed
            .firewalls
            .push(wire(json!({ "name": "default-allow-ssh" })));
        let debian = json!({ "name": "debian", "architecture": "ARM64", "status": READY });
        listed.images.push(wire(debian));
        listed.networks.push(wire(json!({ "name": "default" })));
        let region = format!("{LINK}/regions/europe-west1");
        let taken = json!({ "name": NAME, "description": "theirs", "region": region });
        listed.addresses.push(wire(taken));
        let theirs = planned(None, &listed).expect("the machine's steps");
        assert_eq!(theirs, ours);
    }

    #[test]
    fn an_address_the_locket_did_not_make_with_a_machines_name_is_found_unowned() {
        let machine = forge(DAILY);
        let mut listed = created(&machine);
        listed.addresses.clear();
        let region = format!("{LINK}/regions/us-central1");
        let taken = json!({ "name": NAME, "description": "theirs", "region": region });
        listed.addresses.push(wire(taken));
        let foreign = Foreign {
            host: FORGE.to_owned(),
            resources: vec![format!("address `{NAME}`")],
        };
        let unowned = Found {
            thing: Compared::Foreign(foreign),
            owned: false,
        };
        let found = found(slice::from_ref(&machine), &listed, &locket());
        assert!(found.contains(&unowned), "{found:?}");
        assert_eq!(super::found(&[], &listed, &locket()).len(), 1);
    }

    #[test]
    fn a_boot_image_ready_in_the_project_is_not_imported_again() {
        let machine = forge(PLAIN);
        let mut listed = created(&machine);
        listed.instances.clear();
        listed.disks.clear();
        listed.images.push(labelled(BOOT, READY));
        let steps = |listed: &Listed| planned(Some(&machine), listed).expect("the steps");
        let deleted = [BOOT];
        assert_eq!(
            steps(&listed),
            instance_created(PLAIN, Vec::new(), &deleted)
        );
        listed.images[0].status = Some("PENDING".to_owned());
        let imported = vec![Step::DeleteImage(BOOT.to_owned()), import_boot()];
        assert_eq!(steps(&listed), instance_created(PLAIN, imported, &deleted));
    }

    // A creation that failed after its import leaves the boot image ready, for the platform the
    // host had then.
    #[test]
    fn a_boot_image_for_another_architecture_is_imported_again() {
        let machine = forge(PLAIN);
        let mut listed = created(&machine);
        listed.instances.clear();
        listed.disks.clear();
        let mut image = labelled(BOOT, READY);
        image.architecture = Some("X86_64".to_owned());
        listed.images.push(image);
        let steps = planned(Some(&machine), &listed);
        let imported = vec![Step::DeleteImage(BOOT.to_owned()), import_boot()];
        let expected = instance_created(PLAIN, imported, &[BOOT]);
        assert_eq!(steps.expect("the machine's steps"), expected);
    }

    #[test]
    fn an_instance_created_deletes_its_boot_image() {
        let machine = forge(PLAIN);
        let mut listed = created(&machine);
        listed.instances.clear();
        listed.disks.clear();
        listed.images.push(labelled("test-0e5751c026e543b2", READY));
        let steps = planned(Some(&machine), &listed);
        let deleted = ["test-0e5751c026e543b2", BOOT];
        let expected = instance_created(PLAIN, vec![import_boot()], &deleted);
        assert_eq!(steps.expect("the machine's steps"), expected);
    }
}
