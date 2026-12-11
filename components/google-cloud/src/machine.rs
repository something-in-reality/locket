//! A host's machine as a Compute Engine instance: the names and labels of what makes it, what the
//! project holds of it, its creation's body, its snapshot schedule, and how a plan shows it.
//!
//! A machine's settings are [`Settings`]: its zone, its machine type, the size of its boot disk,
//! its image's where none is stated, and its boot disk's snapshot schedule. Its instance is
//! `<locket>-<host>`, labelled with the locket's id, the host and the platform, and holds the file
//! name of its image in its metadata. It is on the locket's network, `<locket>`, in auto mode with
//! an MTU of 1500, which carries the locket's owner text as its description: it is made before the
//! locket's first machine and deleted after its last, with the boot images the locket keeps. A
//! boot image the locket keeps is labelled with its id, or described by its mark, and with no
//! host; once a new one is imported, each other the locket keeps of its architecture is deleted.
//! Its ports are admitted from anywhere by the firewall rule `<locket>-<host>` of the locket's
//! network, which targets the instance's tag of that name and carries the locket's owner text as its
//! description. Its external address is the static address `<locket>-<host>` of its zone's
//! region, premium tier, which carries the locket's owner text as its description: it is reserved before
//! the instance is made and released after it is deleted, so a machine made again keeps its
//! address. Its snapshot schedule is the resource policy `<locket>-<host>` of its zone's region,
//! which carries the locket's owner text as its description: it is made after the instance, attached to
//! its boot disk, and deleted after it; it snapshots from midnight UTC, labels each snapshot with
//! the locket's id and the host, and deletes each once it is kept its period. A change of zone or
//! platform replaces the instance: the old one is deleted before the new one is made, as the
//! address is on one instance at a time, and the address is kept where the region is; its machine
//! type, a larger disk, its snapshot schedule and its ports change in place.

use std::collections::BTreeMap;

use bytesize::ByteSize;
use jiff::SignedDuration;
use locket::schema::identity::{self, Id};
use locket::schema::object::Hash;
use locket::schema::provider::Resource;
use locket::schema::provider::machine::{self as machines, KIND, Machine, Platform, Ports};
use locket::schema::{Error, Result};
use serde_json::{Value, json};

use crate::settings::{Schedule, Settings, Zone};
use crate::wire::{
    Address, Bucket, Disk, Firewall, Image, Instance, MetadataItem, Network, ResourcePolicy,
};

/// The label of what the locket makes, holding its id in z-base-32.
pub(crate) const LOCKET: &str = "locket";

/// The MTU of the locket's network.
const MTU: u16 = 1500;

/// The locket the provider makes things for: its name, which names them, and its id, which marks
/// and labels them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Locket {
    pub(crate) name: String,
    pub(crate) id: Id<identity::Locket>,
}

impl Locket {
    /// Returns the locket's owner text, a description of what it makes.
    pub(crate) fn owner(&self) -> String {
        provider::owner(&self.id)
    }

    /// Returns whether `description` is the locket's owner text.
    pub(crate) fn marks(&self, description: Option<&str>) -> bool {
        description.is_some_and(|description| provider::is_owner(description, &self.id))
    }

    /// Returns the value of the label [`LOCKET`] of what the locket makes: its id in
    /// z-base-32.
    pub(crate) fn label(&self) -> String {
        self.id.to_z32()
    }

    /// Returns whether `labels` hold the label [`LOCKET`] with the locket's id.
    pub(crate) fn labels(&self, labels: &BTreeMap<String, String>) -> bool {
        labels.get(LOCKET) == Some(&self.label())
    }
}

/// The label of an instance, of a staging bucket and of a snapshot, holding the host it is of.
pub(crate) const HOST: &str = "locket-host";

/// The label of an instance holding its platform.
const PLATFORM: &str = "locket-platform";

/// The metadata of an instance holding the file name of its image.
const IMAGE: &str = "locket-image";

/// The machine series whose disks are Hyperdisk, which take no Persistent Disk.
const HYPERDISK: [&str; 9] = ["c4", "c4a", "c4d", "n4", "n4a", "n4d", "m4", "x4", "h4d"];

/// When a snapshot schedule's cycle starts, in UTC.
const START: &str = "00:00";

/// The status of an image that disks may be made from.
const READY: &str = "READY";

/// What the project holds that makes the locket's machines, as it lists them.
#[derive(Debug, Clone, Default)]
pub(crate) struct Listed {
    /// The project's id, which names its staging buckets.
    pub(crate) project: String,
    /// Its instances, of every zone.
    pub(crate) instances: Vec<Instance>,
    /// Its firewall rules.
    pub(crate) firewalls: Vec<Firewall>,
    /// Its reserved addresses, of every region.
    pub(crate) addresses: Vec<Address>,
    /// Its disks, of every zone.
    pub(crate) disks: Vec<Disk>,
    /// Its resource policies, of every region.
    pub(crate) policies: Vec<ResourcePolicy>,
    /// Its networks.
    pub(crate) networks: Vec<Network>,
    /// Its images.
    pub(crate) images: Vec<Image>,
    /// Its Cloud Storage buckets, staging buckets among them.
    pub(crate) buckets: Vec<Bucket>,
}

/// One request, or one upload, that makes a host's machine what is stated.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    /// Makes the locket's network, of this body ([`auto_network`]).
    MakeNetwork(Value),
    /// Reserves the host's external address in `region`, of this body ([`reservation`]).
    Reserve { region: String, body: Value },
    /// Releases the external address `name` of `region`.
    Release { region: String, name: String },
    /// Makes the host's staging bucket, of this body ([`staging_bucket`]).
    MakeBucket(Value),
    /// Uploads the machine's image file to `bucket`, imports it as the boot image `name` of
    /// `architecture`, then deletes each image of `superseded`.
    ImportBoot {
        name: String,
        bucket: String,
        architecture: &'static str,
        superseded: Vec<String>,
    },
    /// Uploads the volume of the machine's credential to `bucket`, and imports it as the image
    /// `name`, labelled with the machine's host.
    ImportVolume { name: String, bucket: String },
    /// Makes the instance `name` of `settings`, its boot disk from the image `boot` and its
    /// credential's disk from the image `volume`, with the external address `name` of its region.
    Insert {
        name: String,
        settings: Settings,
        boot: String,
        volume: String,
    },
    /// Stops the instance `name` of `zone`.
    Stop { zone: Zone, name: String },
    /// Sets the machine type of the instance `name` of `zone`, which is stopped.
    SetMachineType {
        zone: Zone,
        name: String,
        machine_type: String,
    },
    /// Starts the instance `name` of `zone`.
    Start { zone: Zone, name: String },
    /// Deletes the instance `name` of `zone`, and the disks it deletes with it.
    DeleteInstance { zone: Zone, name: String },
    /// Grows the disk `name` of `zone` to `gib` GiB.
    Resize { zone: Zone, name: String, gib: u64 },
    /// Makes the firewall rule of this body ([`firewall`]).
    MakeRule(Value),
    /// Changes the firewall rule `name` to this body ([`firewall`]).
    ChangeRule { name: String, body: Value },
    /// Deletes the firewall rule `name`.
    DeleteRule(String),
    /// Makes the snapshot schedule of this body in `region` ([`schedule`]).
    MakeSchedule { region: String, body: Value },
    /// Changes the snapshot schedule at `policy`, its path below the project, by this body
    /// ([`reschedule`]).
    ChangeSchedule { policy: String, body: Value },
    /// Attaches the snapshot schedule at `policy` to the disk `disk` of `zone`.
    Attach {
        zone: Zone,
        disk: String,
        policy: String,
    },
    /// Detaches the snapshot schedule at `policy` from the disk `disk` of `zone`.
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

/// Returns the name of `host`'s staging bucket in `project`, in the locket `locket`:
/// `<project>-<locket>-<host>`.
pub(crate) fn staging(project: &str, locket: &str, host: &str) -> String {
    format!("{project}-{locket}-{host}")
}

/// Returns the body of the creation of `host`'s staging bucket `name` in `region`, in `locket`:
/// labelled with the locket's id and the host, its objects reached by IAM alone and kept no time
/// once deleted.
pub(crate) fn staging_bucket(locket: &Locket, host: &str, name: &str, region: &str) -> Value {
    json!({
        "name": name,
        "location": region,
        "labels": { LOCKET: locket.label(), HOST: host },
        "iamConfiguration": {
            "uniformBucketLevelAccess": { "enabled": true },
            "publicAccessPrevention": "enforced",
        },
        "softDeletePolicy": { "retentionDurationSeconds": "0" },
    })
}

/// Returns whether making `stated` makes an instance: the project holds none of its host, or
/// holds one of another zone or platform.
pub(crate) fn makes(stated: &Machine, listed: &Listed, locket: &Locket) -> bool {
    let mut held = machines(listed, locket).into_iter();
    let held = held.find(|held| held.host == stated.host);
    held.is_none_or(|held| replaced(&held, stated))
}

/// Returns `import`, preceded by the deletion of the image `held` where the project holds it not
/// ready, and no step where it holds it ready.
fn imported(held: Option<&Image>, import: Step) -> Vec<Step> {
    match held {
        Some(image) if image.status.as_deref() == Some(READY) => Vec::new(),
        Some(image) => vec![Step::DeleteImage(image.name.clone()), import],
        None => vec![import],
    }
}

/// Returns the steps, in order, that make the machine of `host` in a project that holds
/// `listed` what `stated` states, or delete it where `stated` is `None`. `boot` is the name of
/// the image `stated`'s image file is kept as, read where its instance is made ([`makes`]).
///
/// What the locket holds of the host and `stated` does not keep is deleted first: the instance
/// where it is deleted or replaced; each snapshot schedule but the one of a kept instance that
/// states one, detached from its disk where the instance is kept; the firewall rule where no port
/// is stated; each address of another region. Then what is stated and not held is made: the
/// network; where an instance is made, its address, the staging bucket, the boot image and the
/// credential's volume, then the instance; where it is kept, its machine type between a stop and
/// a start, and its disk grown. Then what was staged is deleted, the firewall rule is made or
/// changed, and the snapshot schedule made or changed and attached. Where `stated` is `None` and
/// no other instance of the locket remains, the network and the boot images the locket keeps are
/// deleted last.
///
/// # Errors
///
/// [`Error::Reject`] where `stated` is no machine Compute Engine runs, its disk shrinks, or the
/// project holds a thing of its names the locket did not make ([`check`]).
///
/// # Panics
///
/// Panics where an instance is made and `boot` is `None`.
pub(crate) fn steps(
    host: &str,
    stated: Option<&Machine>,
    listed: &Listed,
    boot: Option<&str>,
    locket: &Locket,
) -> Result<Vec<Step>> {
    check(stated.map(std::slice::from_ref).unwrap_or_default(), listed, locket)?;
    let to = stated.map(settings).transpose()?;
    let name = instance(&locket.name, host);
    let mut held = machines(listed, locket).into_iter();
    let from = held.find(|held| held.host == host);
    let from = from.as_ref().map(settings).transpose()?;
    let made = stated.is_some_and(|stated| makes(stated, listed, locket));
    let (in_place, removed) = match from {
        Some(from) if stated.is_some() && !made => (Some(from), None),
        from => (None, from),
    };
    let region = to.as_ref().map(|to| to.zone.region());
    let snapshots = to.as_ref().and_then(|to| to.snapshots);
    let disk = in_place.as_ref().and_then(|held| {
        (listed.disks.iter())
            .find(|disk| disk.name == name && last(&disk.zone) == held.zone.as_str())
    });
    let policies = listed.policies.iter();
    let policies: Vec<&ResourcePolicy> = policies
        .filter(|policy| policy.name == name && scheduled(policy, locket))
        .collect();
    let keeps = |policy: &ResourcePolicy| {
        in_place.is_some() && snapshots.is_some() && Some(last(&policy.region)) == region
    };
    let addresses = listed.addresses.iter();
    let regions: Vec<&str> = addresses
        .filter(|address| address.name == name && reserved(address, locket))
        .filter_map(|address| Some(last(address.region.as_deref()?)))
        .collect();
    let rule = (listed.firewalls.iter()).find(|rule| rule.name == name && owned(rule, locket));
    let opened = stated.and_then(|stated| firewall(stated, locket));
    let staging = staging(&listed.project, &locket.name, host);
    let staged = (listed.buckets.iter())
        .any(|bucket| bucket.name == staging && locket.labels(&bucket.labels));
    let volume = volume(&locket.name, host);
    let volume_held = (listed.images.iter())
        .find(|image| image.name == volume && locket.labels(&image.labels));
    let mut steps = Vec::new();

    if let Some(removed) = removed {
        steps.push(Step::DeleteInstance {
            zone: removed.zone,
            name: name.clone(),
        });
    }
    for policy in policies.iter().filter(|policy| !keeps(policy)) {
        let path = path(&policy.self_link).to_owned();
        if let Some((held, disk)) = in_place.as_ref().zip(disk.filter(|disk| attached(disk, policy))) {
            steps.push(Step::Detach {
                zone: held.zone.clone(),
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

    let network_held = (listed.networks.iter())
        .any(|network| network.name == locket.name && networked(network, locket));
    if stated.is_some() && !network_held {
        steps.push(Step::MakeNetwork(auto_network(locket)));
    }
    if let (Some(stated), Some(to)) = (stated.filter(|_| made), &to) {
        let region = to.zone.region();
        if !regions.contains(&region) {
            steps.push(Step::Reserve {
                region: region.to_owned(),
                body: reservation(locket, host),
            });
        }
        if !staged {
            steps.push(Step::MakeBucket(staging_bucket(
                locket, host, &staging, region,
            )));
        }
        let boot = boot.expect("the boot image of an instance made is named, as `makes` states");
        let architecture = architecture(stated.platform)?;
        let superseded = superseded(&listed.images, locket, boot, architecture);
        let image = (listed.images.iter()).find(|image| image.name == boot && kept(image, locket));
        steps.extend(imported(
            image,
            Step::ImportBoot {
                name: boot.to_owned(),
                bucket: staging.clone(),
                architecture,
                superseded: superseded.into_iter().map(str::to_owned).collect(),
            },
        ));
        steps.extend(imported(
            volume_held,
            Step::ImportVolume {
                name: volume.clone(),
                bucket: staging.clone(),
            },
        ));
        steps.push(Step::Insert {
            name: name.clone(),
            settings: to.clone(),
            boot: boot.to_owned(),
            volume: volume.clone(),
        });
    }
    if let (Some(from), Some(to)) = (&in_place, &to) {
        let zone = &to.zone;
        if from.machine_type != to.machine_type {
            steps.push(Step::Stop {
                zone: zone.clone(),
                name: name.clone(),
            });
            steps.push(Step::SetMachineType {
                zone: zone.clone(),
                name: name.clone(),
                machine_type: to.machine_type.clone(),
            });
            steps.push(Step::Start {
                zone: zone.clone(),
                name: name.clone(),
            });
        }
        if let (Some(held), Some(stated)) = (from.disk, to.disk)
            && stated < held
        {
            return Err(Error::Reject(format!(
                "the disk of machine `{host}` is {held}, and a disk does not shrink"
            )));
        }
        if let Some(gib) = to.disk_gib().filter(|_| from.disk != to.disk) {
            steps.push(Step::Resize {
                zone: zone.clone(),
                name: name.clone(),
                gib,
            });
        }
    }

    if made || volume_held.is_some() {
        steps.push(Step::DeleteImage(volume));
    }
    if made || staged {
        steps.push(Step::Unstage { bucket: staging });
    }
    let ports = stated.map(|stated| sorted(&stated.ports));
    match (rule, opened) {
        (None, Some(body)) => steps.push(Step::MakeRule(body)),
        (Some(rule), Some(body)) if Some(admitted(Some(rule))) != ports => {
            steps.push(Step::ChangeRule {
                name: name.clone(),
                body,
            });
        }
        _ => {}
    }
    if let (Some(to), Some(snapshots)) = (&to, snapshots) {
        let policy = policy(&locket.name, host, &to.zone);
        let held = policies.iter().copied().find(|policy| keeps(policy));
        match held {
            Some(held) if held_schedule(held) == Some(snapshots) => {}
            Some(_) => steps.push(Step::ChangeSchedule {
                policy: policy.clone(),
                body: reschedule(snapshots),
            }),
            None => steps.push(Step::MakeSchedule {
                region: to.zone.region().to_owned(),
                body: schedule(locket, host, snapshots),
            }),
        }
        if !held.is_some_and(|held| disk.is_some_and(|disk| attached(disk, held))) {
            steps.push(Step::Attach {
                zone: to.zone.clone(),
                disk: name.clone(),
                policy,
            });
        }
    }

    let others = (listed.instances.iter())
        .any(|instance| ours(instance, locket) && instance.name != name);
    if stated.is_none() && !others {
        if network_held {
            steps.push(Step::DeleteNetwork(locket.name.clone()));
        }
        let images = listed.images.iter().filter(|image| kept(image, locket));
        steps.extend(images.map(|image| Step::DeleteImage(image.name.clone())));
    }
    Ok(steps)
}

/// Returns the name of `host`'s instance, boot disk, firewall rule, address and snapshot schedule
/// in the locket `locket`: `<locket>-<host>`.
pub(crate) fn instance(locket: &str, host: &str) -> String {
    format!("{locket}-{host}")
}

/// Returns the path below its project of the network of the locket `locket`:
/// `global/networks/<locket>`.
pub(crate) fn network(locket: &str) -> String {
    format!("global/networks/{locket}")
}

/// Returns the body of the creation of `locket`'s network: in auto mode, which makes a subnet in
/// each region, with an MTU of [`MTU`], owned as the locket's.
pub(crate) fn auto_network(locket: &Locket) -> Value {
    json!({
        "name": locket.name,
        "description": locket.owner(),
        "autoCreateSubnetworks": true,
        "mtu": MTU,
    })
}

/// Returns whether `locket` made `network`: it carries the locket's owner text.
pub(crate) fn networked(network: &Network, locket: &Locket) -> bool {
    locket.marks(network.description.as_deref())
}

/// Returns the name of the disk, and of the image it is made from, that carries `host`'s
/// credential: `<locket>-<host>-volume`.
pub(crate) fn volume(locket: &str, host: &str) -> String {
    format!("{locket}-{host}-volume")
}

/// Returns the name of the image the locket keeps of the image file whose content `hash` names:
/// `<locket>-<hash>`, the hash's first 32 digits.
pub(crate) fn image(locket: &str, hash: &Hash) -> String {
    let hash = hash.to_string();
    format!("{locket}-{}", &hash[..32])
}

/// Returns whether `image` is one `locket` keeps for its instances' boot disks: labelled with the
/// locket's id or described by its mark, and labelled with no host, as a credential's volume is.
pub(crate) fn kept(image: &Image, locket: &Locket) -> bool {
    let ours = locket.labels(&image.labels) || locket.marks(image.description.as_deref());
    ours && !image.labels.contains_key(HOST)
}

/// Returns the names of the images of `images` that the boot image `name` of `architecture`
/// replaces once imported: each other image `locket` keeps of that architecture.
pub(crate) fn superseded<'i>(
    images: &'i [Image],
    locket: &Locket,
    name: &str,
    architecture: &str,
) -> Vec<&'i str> {
    let superseded = images.iter().filter(|image| {
        kept(image, locket)
            && image.name != name
            && image.architecture.as_deref() == Some(architecture)
    });
    superseded.map(|image| image.name.as_str()).collect()
}

/// Returns Compute Engine's name of `platform`'s architecture.
///
/// # Errors
///
/// [`Error::Reject`] for a platform Compute Engine does not run.
pub(crate) fn architecture(platform: Platform) -> Result<&'static str> {
    match platform {
        Platform::Aarch64Linux => Ok("ARM64"),
        Platform::X8664Linux => Ok("X86_64"),
        Platform::Aarch64Darwin => Err(Error::Reject(
            "Compute Engine runs no `aarch64-darwin`".into(),
        )),
    }
}

/// Returns the disk type of a disk of `machine_type`, with the smallest size in GiB it takes:
/// Hyperdisk Balanced, 4 GiB, for a series of [`HYPERDISK`], and otherwise balanced Persistent
/// Disk, 10 GiB.
pub(crate) fn disk_type(machine_type: &str) -> (&'static str, u64) {
    let series = machine_type.split('-').next().unwrap_or_default();
    if HYPERDISK.contains(&series) {
        ("hyperdisk-balanced", 4)
    } else {
        ("pd-balanced", 10)
    }
}

/// Returns the last segment of `link`, a Compute Engine URL or a bare name.
pub(crate) fn last(link: &str) -> &str {
    link.rsplit('/').next().unwrap_or(link)
}

/// Returns a resource policy's path below its project, `regions/<region>/resourcePolicies/<name>`,
/// from a link to it.
fn path(link: &str) -> &str {
    link.find("regions/").map_or(link, |start| &link[start..])
}

/// Returns `machine`'s settings, in a platform Compute Engine runs.
///
/// # Errors
///
/// [`Error::Reject`] naming what is not: what the grammar of [`Settings`] refuses, or the
/// platform.
pub(crate) fn stated(machine: &Machine) -> Result<Settings> {
    architecture(machine.platform)?;
    settings(machine)
}

/// Returns `machine`'s settings, as its table states them in their grammar ([`Settings`]).
///
/// # Errors
///
/// [`Error::Reject`] naming the machine and what the grammar refuses.
pub(crate) fn settings(machine: &Machine) -> Result<Settings> {
    provider::table(&format!("machine `{}`", machine.host), &machine.settings)
}

/// Returns `ports`, each protocol's sorted and without repeats.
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

/// Returns the ports `firewall` admits, of single ports of TCP and UDP: none where there is no
/// rule.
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

/// Returns the body of the firewall rule of `locket`'s network that admits `machine`'s ports from
/// anywhere, or `None` where it admits none.
pub(crate) fn firewall(machine: &Machine, locket: &Locket) -> Option<Value> {
    let ports = sorted(&machine.ports);
    let allowed: Vec<Value> = [("tcp", &ports.tcp), ("udp", &ports.udp)]
        .into_iter()
        .filter(|(_, ports)| !ports.is_empty())
        .map(|(protocol, ports)| {
            let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
            json!({ "IPProtocol": protocol, "ports": ports })
        })
        .collect();
    let name = instance(&locket.name, &machine.host);
    (!allowed.is_empty()).then(|| {
        json!({
            "name": name,
            "description": locket.owner(),
            "network": network(&locket.name),
            "direction": "INGRESS",
            "sourceRanges": ["0.0.0.0/0"],
            "targetTags": [name],
            "allowed": allowed,
        })
    })
}

/// Returns whether `locket` made `instance`: it carries the locket's label.
pub(crate) fn ours(instance: &Instance, locket: &Locket) -> bool {
    locket.labels(&instance.labels)
}

/// Returns whether `locket` made `firewall`: it carries the locket's owner text.
pub(crate) fn owned(firewall: &Firewall, locket: &Locket) -> bool {
    locket.marks(firewall.description.as_deref())
}

/// Returns whether `locket` reserved `address`: it carries the locket's owner text.
pub(crate) fn reserved(address: &Address, locket: &Locket) -> bool {
    locket.marks(address.description.as_deref())
}

/// Returns whether `locket` made `policy`: it carries the locket's owner text.
pub(crate) fn scheduled(policy: &ResourcePolicy, locket: &Locket) -> bool {
    locket.marks(policy.description.as_deref())
}

/// Returns whether `policy` is attached to `disk`.
pub(crate) fn attached(disk: &Disk, policy: &ResourcePolicy) -> bool {
    let link = path(&policy.self_link);
    disk.resource_policies.iter().any(|held| path(held) == link)
}

/// Returns the body of the reservation of `host`'s external address in `locket`.
pub(crate) fn reservation(locket: &Locket, host: &str) -> Value {
    json!({
        "name": instance(&locket.name, host),
        "description": locket.owner(),
        "addressType": "EXTERNAL",
        "networkTier": "PREMIUM",
    })
}

/// Returns the path of `host`'s snapshot schedule in `zone`'s region, in the locket `locket`, as
/// a disk's request to attach or detach it names it.
pub(crate) fn policy(locket: &str, host: &str, zone: &Zone) -> String {
    format!(
        "regions/{}/resourcePolicies/{}",
        zone.region(),
        instance(locket, host)
    )
}

/// Returns `schedule` as a resource policy's `snapshotSchedulePolicy` states its cycle and its
/// retention: daily for a schedule of a day, and hourly otherwise.
fn cycle(schedule: Schedule) -> Value {
    let cycle = match schedule.hours() {
        24 => json!({ "dailySchedule": { "daysInCycle": 1, "startTime": START } }),
        hours => json!({ "hourlySchedule": { "hoursInCycle": hours, "startTime": START } }),
    };
    json!({
        "schedule": cycle,
        "retentionPolicy": {
            "maxRetentionDays": schedule.days(),
            "onSourceDiskDelete": "APPLY_RETENTION_POLICY",
        },
    })
}

/// Returns the body of the creation of `host`'s snapshot schedule `schedule` in `locket`: owned
/// as the locket's, its snapshots labelled with the locket's id and the host.
pub(crate) fn schedule(locket: &Locket, host: &str, schedule: Schedule) -> Value {
    let mut policy = cycle(schedule);
    policy["snapshotProperties"] = json!({ "labels": { LOCKET: locket.label(), HOST: host } });
    json!({
        "name": instance(&locket.name, host),
        "description": locket.owner(),
        "snapshotSchedulePolicy": policy,
    })
}

/// Returns the body of the change of a snapshot schedule's cycle and retention to `schedule`.
pub(crate) fn reschedule(schedule: Schedule) -> Value {
    json!({ "snapshotSchedulePolicy": cycle(schedule) })
}

/// Returns the schedule `policy` holds, where it holds one of whole hours dividing a day or a
/// day, each snapshot kept whole days.
pub(crate) fn held_schedule(policy: &ResourcePolicy) -> Option<Schedule> {
    let held = policy.snapshot_schedule_policy.as_ref()?;
    let cycle = held.schedule.as_ref()?;
    let hourly = cycle
        .hourly_schedule
        .as_ref()
        .and_then(|cycle| cycle.hours_in_cycle);
    let daily = (cycle.daily_schedule.as_ref())
        .and_then(|cycle| cycle.days_in_cycle)
        .map(|days| days.saturating_mul(24));
    let hours = hourly.or(daily)?;
    let days = held.retention_policy.as_ref()?.max_retention_days?;
    let every = SignedDuration::from_hours(hours);
    let keep = SignedDuration::from_hours(days.saturating_mul(24));
    Schedule::new(every, keep).ok()
}

/// Returns the machine `instance` is, where `locket` made it, with the ports the locket's rule of
/// `listed` admits it, the snapshot schedule of the locket's attached to its boot disk, and no
/// credential.
pub(crate) fn held(instance: &Instance, locket: &Locket, listed: &Listed) -> Option<Machine> {
    if !ours(instance, locket) {
        return None;
    }
    let host = instance.labels.get(HOST)?.clone();
    let platform = match instance.labels.get(PLATFORM)?.as_str() {
        "aarch64-linux" => Platform::Aarch64Linux,
        "x86_64-linux" => Platform::X8664Linux,
        _ => return None,
    };
    let image = instance
        .metadata
        .items
        .iter()
        .find(|item| item.key == IMAGE)?
        .value
        .clone();
    let zone = last(&instance.zone);
    let boot = instance.disks.iter().find(|disk| disk.boot);
    let disk = boot
        .and_then(|boot| boot.source.as_deref())
        .and_then(|source| {
            (listed.disks.iter()).find(|disk| disk.name == last(source) && last(&disk.zone) == zone)
        });
    let snapshots = disk.and_then(|disk| {
        let mut policies = listed.policies.iter().filter(|policy| {
            policy.name == instance.name && scheduled(policy, locket) && attached(disk, policy)
        });
        policies.find_map(held_schedule)
    });
    let settings = Settings {
        zone: zone.parse().ok()?,
        machine_type: last(&instance.machine_type).to_owned(),
        disk: boot
            .and_then(|boot| boot.disk_size_gb.as_deref()?.parse().ok())
            .map(ByteSize::gib),
        snapshots,
    };
    let firewall = listed
        .firewalls
        .iter()
        .find(|firewall| firewall.name == instance.name && owned(firewall, locket));
    Some(Machine {
        host,
        platform,
        settings: provider::written(&settings),
        image,
        credential: Vec::new(),
        ports: admitted(firewall),
    })
}

/// Returns each machine `locket` made of `listed`, as the project holds it.
pub(crate) fn machines(listed: &Listed, locket: &Locket) -> Vec<Machine> {
    let instances = listed.instances.iter();
    instances
        .filter_map(|instance| held(instance, locket, listed))
        .collect()
}

/// Returns each machine `locket` made of `listed`, with the addresses the project assigned it.
pub(crate) fn addressed(listed: &Listed, locket: &Locket) -> Vec<machines::Held> {
    let instances = listed.instances.iter();
    let ours = instances.filter(|instance| ours(instance, locket));
    ours.filter_map(|instance| {
        Some(machines::Held {
            host: instance.labels.get(HOST)?.clone(),
            addresses: addresses(instance),
        })
    })
    .collect()
}

/// Returns the addresses of `instance`: its external IPv4 and IPv6 addresses, then its internal
/// one.
pub(crate) fn addresses(instance: &Instance) -> Vec<String> {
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
    let internal = interfaces
        .iter()
        .filter_map(|interface| interface.network_ip.clone());
    external.chain(internal).collect()
}

/// Returns whether the instance of `from` is replaced to make it `to`: its zone or its platform
/// differs.
pub(crate) fn replaced(from: &Machine, to: &Machine) -> bool {
    let zone = |machine: &Machine| settings(machine).ok().map(|settings| settings.zone);
    zone(from) != zone(to) || from.platform != to.platform
}

/// Returns `machine` as a plan shows it: the kind `machine`, its host, and its platform, its
/// settings as their grammar writes them, and its ports, sorted.
pub(crate) fn resource(machine: &Machine) -> Resource {
    let table = settings(machine).map_or_else(
        |_| machine.settings.clone(),
        |settings| provider::written(&settings),
    );
    let mut state = format!("{} {table}", machine.platform);
    let ports = sorted(&machine.ports);
    for (protocol, ports) in [("tcp", &ports.tcp), ("udp", &ports.udp)] {
        if !ports.is_empty() {
            let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
            state.push_str(&format!(" {protocol} {}", ports.join(",")));
        }
    }
    Resource {
        kind: KIND.to_owned(),
        name: machine.host.clone(),
        state,
    }
}

/// Returns `held`, a machine the project holds, as `stated` reads it: with no disk where `stated`
/// states none.
pub(crate) fn as_stated(held: &Machine, stated: &Machine) -> Machine {
    let (Ok(mut held_settings), Ok(stated_settings)) = (settings(held), settings(stated)) else {
        return held.clone();
    };
    if stated_settings.disk.is_none() {
        held_settings.disk = None;
    }
    Machine {
        settings: provider::written(&held_settings),
        ..held.clone()
    }
}

/// Checks that `locket` may make `stated` in a project that holds `listed`.
///
/// # Errors
///
/// [`Error::Reject`] where a stated machine's settings are not a machine's ([`stated`]), or the
/// project holds the locket's network, or an instance, a firewall rule, an address or a snapshot
/// schedule of a stated machine's name, that the locket did not make.
pub(crate) fn check(stated: &[Machine], listed: &Listed, locket: &Locket) -> Result<()> {
    for machine in stated {
        self::stated(machine)?;
    }
    let network = &locket.name;
    if (listed.networks.iter()).any(|held| held.name == *network && !networked(held, locket))
        && !stated.is_empty()
    {
        return Err(Error::Reject(format!(
            "network `{network}` is held and was not made by this locket"
        )));
    }
    for machine in stated {
        let name = instance(&locket.name, &machine.host);
        let named = |held: &str| held == name;
        let taken = if (listed.instances.iter())
            .any(|held| named(&held.name) && !ours(held, locket))
        {
            Some("instance")
        } else if (listed.addresses.iter()).any(|held| named(&held.name) && !reserved(held, locket))
        {
            Some("address")
        } else if (listed.policies.iter()).any(|held| named(&held.name) && !scheduled(held, locket))
        {
            Some("snapshot schedule")
        } else if (listed.firewalls.iter()).any(|held| named(&held.name) && !owned(held, locket)) {
            Some("firewall rule")
        } else {
            None
        };
        if let Some(what) = taken {
            return Err(Error::Reject(format!(
                "{what} `{name}` is held and was not made by this locket"
            )));
        }
    }
    Ok(())
}

/// Returns the body of the creation of the instance of `machine`, whose settings are `settings`,
/// in `locket` and on its network, its boot disk made from the image `boot` and its credential's
/// disk from the image `volume`, both in `project`, and its external address `address`.
pub(crate) fn insert(
    machine: &Machine,
    settings: &Settings,
    locket: &Locket,
    project: &str,
    boot: &str,
    volume: &str,
    address: &str,
) -> Value {
    let (zone, machine_type) = (settings.zone.as_str(), settings.machine_type.as_str());
    let (disk_type, smallest) = disk_type(machine_type);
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
    let image = MetadataItem {
        key: IMAGE.into(),
        value: machine.image.clone(),
    };
    json!({
        "name": name,
        "machineType": format!("zones/{zone}/machineTypes/{machine_type}"),
        "labels": { LOCKET: locket.label(), HOST: machine.host, PLATFORM: platform },
        "metadata": { "items": [image] },
        "tags": { "items": [name] },
        "disks": [
            { "boot": true, "autoDelete": true, "initializeParams": boot },
            {
                "autoDelete": true,
                "deviceName": "locket",
                "initializeParams": {
                    "diskName": self::volume(&locket.name, &machine.host),
                    "diskType": disk_type,
                    "diskSizeGb": smallest.to_string(),
                    "sourceImage": format!("projects/{project}/global/images/{volume}"),
                },
            },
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
    use std::assert_matches;

    use locket::schema::identity::{Root, Seed};
    use serde::de::DeserializeOwned;

    use super::*;

    /// The project of each listing.
    const PROJECT: &str = "acme";

    /// The host of the machine stated.
    const FORGE: &str = "forge";

    /// The name of the machine's instance, disk, address, rule and schedule: `<locket>-<host>`.
    const NAME: &str = "test-forge";

    /// The name of the machine's staging bucket: `<project>-<locket>-<host>`.
    const STAGING: &str = "acme-test-forge";

    /// The name of the image of the machine's credential: `<locket>-<host>-volume`.
    const VOLUME: &str = "test-forge-volume";

    /// The name the locket keeps the machine's image file as.
    const BOOT: &str = "test-boot";

    /// The path of the machine's snapshot schedule in `us-central1`.
    const POLICY: &str = "regions/us-central1/resourcePolicies/test-forge";

    /// The project's link in Compute Engine's API, which each listed link begins with.
    const LINK: &str = "https://www.googleapis.com/compute/v1/projects/acme";

    /// A machine in `us-central1-a`, snapshotted daily.
    const DAILY: &str = r#"{ zone = "us-central1-a", machine-type = "c4a-standard-1", snapshots = { every = "1d", keep = "14d" } }"#;

    /// A machine in `us-central1-a`, not snapshotted.
    const PLAIN: &str = r#"{ zone = "us-central1-a", machine-type = "c4a-standard-1" }"#;

    /// Returns the locket `test`.
    fn locket() -> Locket {
        let root = Seed::<Root>::from_hex(&"11".repeat(32)).expect("64 hex characters");
        let name = "test".parse().expect("a locket's name");
        Locket {
            name: "test".to_owned(),
            id: root.child(&name).id(),
        }
    }

    /// Returns the machine of `forge`, of `aarch64-linux`, whose table is `settings`, admitting
    /// TCP's port 22.
    fn forge(settings: &str) -> Machine {
        Machine {
            host: FORGE.to_owned(),
            platform: Platform::Aarch64Linux,
            settings: settings.to_owned(),
            image: "nixos.raw.zst".to_owned(),
            credential: b"credential".to_vec(),
            ports: Ports {
                tcp: vec![22],
                udp: Vec::new(),
            },
        }
    }

    /// Returns `value` read as the API's type `T`.
    fn wire<T: DeserializeOwned>(value: Value) -> T {
        serde_json::from_value(value).expect("a listed object")
    }

    /// Returns the zone `zone`.
    fn zone(zone: &str) -> Zone {
        zone.parse().expect("a zone")
    }

    /// Returns what a project holds once `machine` is made in it: the locket's network, the
    /// machine's address, instance, boot disk, firewall rule and snapshot schedule, and the boot
    /// image the locket keeps, each as the body that made it states it.
    fn made(machine: &Machine) -> Listed {
        let locket = locket();
        let settings = settings(machine).expect("the machine's settings");
        let (zone, region) = (settings.zone.as_str(), settings.zone.region());
        let path = policy(&locket.name, FORGE, &settings.zone);
        let policies: Vec<ResourcePolicy> = (settings.snapshots.into_iter())
            .map(|snapshots| {
                let mut policy = schedule(&locket, FORGE, snapshots);
                policy["region"] = json!(format!("{LINK}/regions/{region}"));
                policy["selfLink"] = json!(format!("{LINK}/{path}"));
                wire(policy)
            })
            .collect();
        let attached: Vec<&str> = (policies.iter())
            .map(|policy| policy.self_link.as_str())
            .collect();
        let mut address = reservation(&locket, FORGE);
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
        let image = json!({
            "name": BOOT,
            "labels": { LOCKET: locket.label() },
            "status": READY,
            "architecture": "ARM64",
        });
        Listed {
            project: PROJECT.to_owned(),
            instances: vec![wire(json!({
                "name": NAME,
                "zone": format!("{LINK}/zones/{zone}"),
                "machineType": machine_type,
                "labels": labels,
                "metadata": { "items": [{ "key": IMAGE, "value": machine.image }] },
                "disks": [boot],
            }))],
            firewalls: firewall(machine, &locket).map(wire).into_iter().collect(),
            addresses: vec![wire(address)],
            disks: vec![wire(json!({
                "name": NAME,
                "zone": format!("{LINK}/zones/{zone}"),
                "resourcePolicies": attached,
            }))],
            policies,
            networks: vec![wire(auto_network(&locket))],
            images: vec![wire(image)],
            buckets: Vec::new(),
        }
    }

    /// Returns the steps that make a machine stated as `settings` whose project holds its network,
    /// address and rule: its staging bucket, then `boot`, then its volume and its instance, then
    /// what was staged deleted.
    fn instance_made(settings: &str, boot: Vec<Step>) -> Vec<Step> {
        let bucket = staging_bucket(&locket(), FORGE, STAGING, "us-central1");
        let volume = Step::ImportVolume {
            name: VOLUME.to_owned(),
            bucket: STAGING.to_owned(),
        };
        let insert = Step::Insert {
            name: NAME.to_owned(),
            settings: super::settings(&forge(settings)).expect("the machine's settings"),
            boot: BOOT.to_owned(),
            volume: VOLUME.to_owned(),
        };
        let unstaged = vec![
            Step::DeleteImage(VOLUME.to_owned()),
            Step::Unstage {
                bucket: STAGING.to_owned(),
            },
        ];
        [vec![Step::MakeBucket(bucket)], boot, vec![volume, insert], unstaged].concat()
    }

    /// Returns the steps that make and attach the daily snapshot schedule of the machine in
    /// `zone`.
    fn scheduled_daily(zone: &str) -> Vec<Step> {
        let settings = settings(&forge(DAILY)).expect("the machine's settings");
        let snapshots = settings.snapshots.expect("a schedule");
        vec![
            Step::MakeSchedule {
                region: "us-central1".to_owned(),
                body: schedule(&locket(), FORGE, snapshots),
            },
            Step::Attach {
                zone: self::zone(zone),
                disk: NAME.to_owned(),
                policy: POLICY.to_owned(),
            },
        ]
    }

    #[test]
    fn a_machine_is_made_network_address_images_instance_rule_then_schedule() {
        let (locket, machine) = (locket(), forge(DAILY));
        let listed = Listed {
            project: PROJECT.to_owned(),
            ..Listed::default()
        };
        let made = [
            Step::MakeNetwork(auto_network(&locket)),
            Step::Reserve {
                region: "us-central1".to_owned(),
                body: reservation(&locket, FORGE),
            },
        ];
        let boot = Step::ImportBoot {
            name: BOOT.to_owned(),
            bucket: STAGING.to_owned(),
            architecture: "ARM64",
            superseded: Vec::new(),
        };
        let rule = Step::MakeRule(firewall(&machine, &locket).expect("a port"));
        let expected = [
            made.to_vec(),
            instance_made(DAILY, vec![boot]),
            vec![rule],
            scheduled_daily("us-central1-a"),
        ];
        let steps = steps(FORGE, Some(&machine), &listed, Some(BOOT), &locket);
        assert_eq!(steps, Ok(expected.concat()));
    }

    #[test]
    fn a_machine_half_made_is_finished_from_what_the_project_holds() {
        let (locket, machine) = (locket(), forge(DAILY));
        let mut listed = made(&machine);
        listed.instances.clear();
        listed.disks.clear();
        listed.policies.clear();
        listed.firewalls.clear();
        let mut staging = staging_bucket(&locket, FORGE, STAGING, "us-central1");
        staging["storageClass"] = json!("STANDARD");
        listed.buckets.push(wire(staging));
        let labels = json!({ LOCKET: locket.label(), HOST: FORGE });
        let volume = json!({ "name": VOLUME, "labels": labels, "status": READY });
        listed.images.push(wire(volume));
        let settings = settings(&machine).expect("the machine's settings");
        let insert = Step::Insert {
            name: NAME.to_owned(),
            settings,
            boot: BOOT.to_owned(),
            volume: VOLUME.to_owned(),
        };
        let finished = [
            insert,
            Step::DeleteImage(VOLUME.to_owned()),
            Step::Unstage {
                bucket: STAGING.to_owned(),
            },
            Step::MakeRule(firewall(&machine, &locket).expect("a port")),
        ];
        let steps = steps(FORGE, Some(&machine), &listed, Some(BOOT), &locket);
        let expected = [finished.to_vec(), scheduled_daily("us-central1-a")];
        assert_eq!(steps, Ok(expected.concat()));
    }

    #[test]
    fn a_machine_as_stated_takes_no_step() {
        for settings in [DAILY, PLAIN] {
            let machine = forge(settings);
            let steps = steps(FORGE, Some(&machine), &made(&machine), None, &locket());
            assert_eq!(steps, Ok(Vec::new()));
        }
    }

    #[test]
    fn a_machine_type_changes_between_a_stop_and_a_start() {
        let listed = made(&forge(PLAIN));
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
        let steps = steps(FORGE, Some(&larger), &listed, None, &locket());
        assert_eq!(steps, Ok(retyped));
    }

    #[test]
    fn a_disk_grows_and_does_not_shrink() {
        let disk = |size: &str| forge(&PLAIN.replace(" }", &format!(r#", disk = "{size}" }}"#)));
        let listed = made(&disk("50GiB"));
        let grown = steps(FORGE, Some(&disk("100GiB")), &listed, None, &locket());
        let resize = Step::Resize {
            zone: zone("us-central1-a"),
            name: NAME.to_owned(),
            gib: 100,
        };
        assert_eq!(grown, Ok(vec![resize]));
        let shrunk = steps(FORGE, Some(&disk("20GiB")), &listed, None, &locket());
        assert_matches!(shrunk, Err(Error::Reject(_)));
    }

    #[test]
    fn a_zone_change_deletes_the_instance_before_it_is_made_again_and_keeps_a_regions_address() {
        let moved = DAILY.replace("us-central1-a", "us-central1-b");
        let deleted = vec![
            Step::DeleteInstance {
                zone: zone("us-central1-a"),
                name: NAME.to_owned(),
            },
            Step::DeleteSchedule(POLICY.to_owned()),
        ];
        let expected = [
            deleted,
            instance_made(&moved, Vec::new()),
            scheduled_daily("us-central1-b"),
        ];
        let listed = made(&forge(DAILY));
        let steps = steps(FORGE, Some(&forge(&moved)), &listed, Some(BOOT), &locket());
        assert_eq!(steps, Ok(expected.concat()));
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
            Step::Reserve {
                region: "europe-west1".to_owned(),
                body: reservation(&locket, FORGE),
            },
        ];
        let mut made_in = instance_made(&moved, Vec::new());
        made_in[0] = Step::MakeBucket(staging_bucket(&locket, FORGE, STAGING, "europe-west1"));
        let listed = made(&forge(PLAIN));
        let steps = steps(FORGE, Some(&forge(&moved)), &listed, Some(BOOT), &locket);
        assert_eq!(steps, Ok([moved_out, made_in].concat()));
    }

    #[test]
    fn a_deleted_machine_releases_its_address_and_the_last_takes_the_network() {
        let mut listed = made(&forge(DAILY));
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
        let last = vec![
            Step::DeleteNetwork("test".to_owned()),
            Step::DeleteImage(BOOT.to_owned()),
        ];
        let steps = |listed: &Listed| steps(FORGE, None, listed, None, &locket());
        assert_eq!(steps(&listed), Ok([deleted.clone(), last].concat()));
        let mut other = listed.instances[0].clone();
        other.name = "test-other".to_owned();
        other.labels.insert(HOST.to_owned(), "other".to_owned());
        listed.instances.push(other);
        assert_eq!(steps(&listed), Ok(deleted));
    }

    #[test]
    fn nothing_the_locket_did_not_make_is_changed() {
        let machine = forge(DAILY);
        let ours = steps(FORGE, None, &made(&machine), None, &locket());
        let mut listed = made(&machine);
        let zone = format!("{LINK}/zones/us-central1-a");
        let machine_type = format!("{zone}/machineTypes/e2-small");
        let web = json!({ "name": "web", "zone": zone, "machineType": machine_type });
        listed.instances.push(wire(web));
        listed.firewalls.push(wire(json!({ "name": "default-allow-ssh" })));
        let debian = json!({ "name": "debian", "architecture": "ARM64", "status": READY });
        listed.images.push(wire(debian));
        listed.networks.push(wire(json!({ "name": "default" })));
        let region = format!("{LINK}/regions/europe-west1");
        let taken = json!({ "name": NAME, "description": "theirs", "region": region });
        listed.addresses.push(wire(taken));
        assert_eq!(steps(FORGE, None, &listed, None, &locket()), ours);
        let stated = steps(FORGE, Some(&machine), &listed, None, &locket());
        assert_matches!(stated, Err(Error::Reject(_)));
    }

    #[test]
    fn a_boot_image_the_locket_keeps_ready_is_not_imported_again() {
        let machine = forge(PLAIN);
        let mut listed = made(&machine);
        listed.instances.clear();
        listed.disks.clear();
        let steps = |listed: &Listed| steps(FORGE, Some(&machine), listed, Some(BOOT), &locket());
        assert_eq!(steps(&listed), Ok(instance_made(PLAIN, Vec::new())));
        listed.images[0].status = Some("PENDING".to_owned());
        let import = Step::ImportBoot {
            name: BOOT.to_owned(),
            bucket: STAGING.to_owned(),
            architecture: "ARM64",
            superseded: Vec::new(),
        };
        let reimported = vec![Step::DeleteImage(BOOT.to_owned()), import];
        assert_eq!(steps(&listed), Ok(instance_made(PLAIN, reimported)));
    }

    #[test]
    fn an_imported_boot_image_deletes_each_other_the_locket_keeps_of_its_architecture() {
        let locket = locket();
        let machine = forge(PLAIN);
        let mut listed = made(&machine);
        listed.instances.clear();
        listed.disks.clear();
        let kept = |name: &str, architecture: &str| {
            let labels = json!({ LOCKET: locket.label() });
            let image = json!({ "name": name, "labels": labels, "architecture": architecture });
            wire(image)
        };
        listed.images = vec![kept("test-old", "ARM64"), kept("test-x86", "X86_64")];
        let import = Step::ImportBoot {
            name: BOOT.to_owned(),
            bucket: STAGING.to_owned(),
            architecture: "ARM64",
            superseded: vec!["test-old".to_owned()],
        };
        let steps = steps(FORGE, Some(&machine), &listed, Some(BOOT), &locket);
        assert_eq!(steps, Ok(instance_made(PLAIN, vec![import])));
    }
}
