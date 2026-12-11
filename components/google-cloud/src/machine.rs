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
    Address, Disk, Firewall, Image, Instance, MetadataItem, Network, ResourcePolicy,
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

/// What the project holds that makes the locket's machines, as it lists them.
#[derive(Debug, Clone, Default)]
pub(crate) struct Listed {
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
impl Locket {
    /// Returns the locket `home` of the tests, whose id is RFC 8032's first public key.
    pub(crate) fn home() -> Locket {
        Locket {
            name: "home".into(),
            id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .expect("RFC 8032's public key"),
        }
    }

    /// Returns the locket `work` of the tests, whose id is RFC 8032's second public key.
    pub(crate) fn work() -> Locket {
        Locket {
            name: "work".into(),
            id: "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"
                .parse()
                .expect("RFC 8032's public key"),
        }
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::provider::{Change, Update};

    use super::*;
    use crate::project::Instances;
    use crate::wire::AggregatedInstances;

    /// Returns the changes that make a project that holds `listed` hold `stated`, for `locket`.
    fn plan(stated: Vec<Machine>, listed: &Listed, locket: &Locket) -> Result<Vec<Change>> {
        check(&stated, listed, locket)?;
        let held = machines(listed, locket)
            .into_iter()
            .map(provider::Held::owned);
        provider::changes::<Instances>(&stated, held.collect())
    }

    /// The image of a machine's credential.
    const VOLUME: &str = "home-forge-volume";

    /// The address reserved for a machine.
    const ADDRESS: &str = "203.0.113.7";

    /// The settings of `forge` the tests state, beside `rest`.
    fn table(zone: &str, rest: &str) -> String {
        format!(r#"{{ zone = "{zone}", machine-type = "c4a-standard-4"{rest} }}"#)
    }

    fn machine(host: &str, settings: &str) -> Machine {
        Machine {
            host: host.into(),
            platform: Platform::Aarch64Linux,
            settings: settings.into(),
            image: "aarch64-linux.raw.zst".into(),
            credential: b"credential".to_vec(),
            ports: Ports {
                tcp: vec![443, 22],
                udp: Vec::new(),
            },
        }
    }

    /// Returns the firewall rule Compute Engine lists for the body `firewall` writes.
    fn rule(body: &Value) -> Firewall {
        serde_json::from_value(body.clone()).expect("a firewall rule")
    }

    /// Returns what the project lists once it made `machine` for the locket `home`: the
    /// locket's network, the instance, its boot disk of 100 GiB, its firewall rule, and the
    /// snapshot schedule its settings state attached to its disk.
    fn listed(machine: &Machine) -> Listed {
        let home = Locket::home();
        let settings = stated(machine).expect("a machine's settings");
        let zone = settings.zone.as_str();
        let body = insert(
            machine,
            &settings,
            &home,
            "acme",
            "home-abab",
            VOLUME,
            ADDRESS,
        );
        let link = "https://www.googleapis.com/compute/v1/projects/acme";
        let mut instance = body.clone();
        instance["zone"] = json!(format!("{link}/zones/{zone}"));
        instance["machineType"] = json!(format!(
            "{link}/{}",
            body["machineType"].as_str().expect("a machine type")
        ));
        instance["disks"][0]["diskSizeGb"] = json!("100");
        instance["disks"][0]["source"] = json!(format!("{link}/zones/{zone}/disks/home-forge"));
        instance["networkInterfaces"][0]["networkIP"] = json!("10.128.0.2");
        let page = json!({ "items": { format!("zones/{zone}"): { "instances": [instance] } } });
        let page: AggregatedInstances = serde_json::from_value(page).expect("a page");
        let instance = page
            .items
            .into_values()
            .next()
            .expect("a zone")
            .instances
            .remove(0);
        let policies: Vec<ResourcePolicy> = (settings.snapshots.iter())
            .map(|&snapshots| {
                let mut policy = schedule(&home, &machine.host, snapshots);
                let region = settings.zone.region();
                policy["region"] = json!(format!("{link}/regions/{region}"));
                policy["selfLink"] = json!(format!(
                    "{link}/{}",
                    self::policy("home", &machine.host, &settings.zone)
                ));
                serde_json::from_value(policy).expect("a resource policy")
            })
            .collect();
        let disk = Disk {
            name: "home-forge".into(),
            zone: format!("{link}/zones/{zone}"),
            resource_policies: policies
                .iter()
                .map(|policy| policy.self_link.clone())
                .collect(),
        };
        Listed {
            instances: vec![instance],
            firewalls: firewall(machine, &home)
                .map(|body| rule(&body))
                .into_iter()
                .collect(),
            addresses: Vec::new(),
            disks: vec![disk],
            policies,
            networks: vec![serde_json::from_value(auto_network(&home)).expect("a network")],
        }
    }

    // An instance made from a machine's body is held as that machine, with what Compute Engine
    // assigned it, the snapshot schedule attached to its disk, and no credential; another
    // locket's instance is not held.
    #[test]
    fn an_instance_is_held_as_its_machine() {
        let forge = machine(
            "forge",
            &table(
                "us-central1-a",
                r#", disk = "100GiB", snapshots = { every = "4h", keep = "14d" }"#,
            ),
        );
        let settings = stated(&forge).expect("the settings");
        let home = Locket::home();
        let body = insert(
            &forge,
            &settings,
            &home,
            "acme",
            "home-abab",
            VOLUME,
            ADDRESS,
        );
        assert_eq!(body["name"], "home-forge");
        assert_eq!(
            body["labels"][LOCKET],
            "47pjoycnsrfmxikm95jh13y88e8qnhzu5kungjpxyepgt7a8krpy"
        );
        assert_eq!(body["disks"][0]["initializeParams"]["diskSizeGb"], "100");
        assert_eq!(
            body["networkInterfaces"][0]["network"],
            "global/networks/home"
        );
        let access = &body["networkInterfaces"][0]["accessConfigs"][0];
        assert_eq!(access["natIP"], ADDRESS);
        assert_eq!(access["networkTier"], "PREMIUM");
        assert_eq!(
            body["disks"][1]["initializeParams"]["diskType"],
            "zones/us-central1-a/diskTypes/hyperdisk-balanced"
        );
        assert_eq!(body["disks"][1]["initializeParams"]["diskSizeGb"], "4");
        let mut listed = listed(&forge);
        let instance = listed.instances[0].clone();
        let held = held(&instance, &home, &listed).expect("the locket's instance");
        let addressed = addressed(&listed, &home);
        assert_eq!(addressed.len(), 1);
        assert_eq!(
            (addressed[0].host.as_str(), addressed[0].addresses.clone()),
            ("forge", vec![ADDRESS.to_owned(), "10.128.0.2".to_owned()])
        );
        assert_eq!(held.credential, b"");
        assert_eq!(
            held.ports,
            Ports {
                tcp: vec![22, 443],
                udp: Vec::new()
            }
        );
        assert_eq!(
            held.settings,
            r#"{ zone = "us-central1-a", machine-type = "c4a-standard-4", disk = "100 GiB", snapshots = { every = "4h", keep = "14d" } }"#
        );
        assert_eq!(self::settings(&held), Ok(settings));
        assert_eq!(super::held(&instance, &Locket::work(), &listed), None);
        listed.disks[0].resource_policies.clear();
        let detached = super::held(&instance, &home, &listed).expect("the locket's instance");
        let detached = self::settings(&detached).expect("the settings");
        assert_eq!(detached.snapshots, None);
        listed.firewalls.clear();
        assert_eq!(
            super::held(&instance, &home, &listed).map(|held| held.ports),
            Some(Ports {
                tcp: Vec::new(),
                udp: Vec::new()
            })
        );
        let closed = Machine {
            ports: Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
            ..forge
        };
        assert_eq!(firewall(&closed, &home), None);
    }

    // A machine of another machine type, a larger disk or another snapshot schedule is updated
    // in place; of another zone or platform, replaced; one whose settings are out of the grammar
    // is refused.
    #[test]
    fn a_plan_updates_in_place_or_replaces() {
        let snapshots = r#", snapshots = { every = "1d", keep = "14d" }"#;
        let held_forge = machine("forge", &table("us-central1-a", snapshots));
        let listed = listed(&held_forge);
        let home = Locket::home();
        let planned = |stated: Machine| plan(vec![stated], &listed, &home);
        let as_held = held(&listed.instances[0], &home, &listed).expect("the locket's instance");
        assert_eq!(planned(held_forge.clone()), Ok(Vec::new()));
        let update = |stated: &Machine| Update {
            from: resource(&as_stated(&as_held, stated)),
            to: resource(stated),
        };
        let updated =
            |stated: Machine| -> Result<Vec<Change>> { Ok(vec![Change::Update(update(&stated))]) };
        let opened = Machine {
            ports: Ports {
                tcp: vec![22, 443, 80],
                udp: Vec::new(),
            },
            ..held_forge.clone()
        };
        assert_eq!(planned(opened.clone()), updated(opened));
        let larger = machine(
            "forge",
            &format!(r#"{{ zone = "us-central1-a", machine-type = "c4a-standard-8"{snapshots} }}"#),
        );
        assert_eq!(planned(larger.clone()), updated(larger));
        let grown = machine(
            "forge",
            &table("us-central1-a", &format!(r#", disk = "200GiB"{snapshots}"#)),
        );
        assert_eq!(planned(grown.clone()), updated(grown));
        let hourly = machine(
            "forge",
            &table(
                "us-central1-a",
                r#", snapshots = { every = "4h", keep = "7d" }"#,
            ),
        );
        assert_eq!(planned(hourly.clone()), updated(hourly));
        let unsnapshotted = machine("forge", &table("us-central1-a", ""));
        assert_eq!(planned(unsnapshotted.clone()), updated(unsnapshotted));
        let moved = machine("forge", &table("europe-west4-a", snapshots));
        assert_eq!(
            planned(moved.clone()),
            Ok(vec![Change::Replace(update(&moved))])
        );
        let x86 = Machine {
            platform: Platform::X8664Linux,
            ..held_forge
        };
        assert_eq!(
            planned(x86.clone()),
            Ok(vec![Change::Replace(update(&x86))])
        );
        for refused in [
            r#"{ zone = "us-central1-a" }"#.to_owned(),
            table("us-central1-a", r#", disk = "big""#),
            table("us-central1-a", r#", cores = 4"#),
        ] {
            let refused = planned(machine("forge", &refused));
            assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
        }
    }

    // A stated machine whose instance, firewall rule, address or snapshot schedule the project
    // holds without the locket's label or mark, or another locket's, is refused, as is any
    // stated machine where the project holds the locket's network without its mark.
    #[test]
    fn a_plan_refuses_a_name_held_unmarked() {
        let home = Locket::home();
        let snapshots = r#", snapshots = { every = "1d", keep = "14d" }"#;
        let forge = machine("forge", &table("us-central1-a", snapshots));
        let held = listed(&forge);
        let refused = |listed: Listed| {
            let planned = plan(vec![forge.clone()], &listed, &home);
            assert!(matches!(planned, Err(Error::Reject(_))), "{planned:?}");
        };
        let mut theirs = held.clone();
        theirs.instances[0].labels.clear();
        refused(theirs);
        let mut theirs = held.clone();
        theirs.instances[0]
            .labels
            .insert(LOCKET.to_owned(), "home".to_owned());
        refused(theirs);
        let mut theirs = held.clone();
        theirs.firewalls[0].description = Some(Locket::work().owner());
        refused(theirs);
        let mut theirs = held.clone();
        theirs.policies[0].description = None;
        refused(theirs);
        let mut theirs = held.clone();
        theirs.networks[0].description = Some("locket home".into());
        refused(theirs);
        let mut address: Address =
            serde_json::from_value(reservation(&home, "forge")).expect("an address");
        assert!(reserved(&address, &home));
        address.description = None;
        refused(Listed {
            addresses: vec![address],
            ..Listed::default()
        });
        let unstated = plan(Vec::new(), &held, &home).map(|changes| changes.len());
        assert_eq!(unstated, Ok(1));
    }

    /// Returns the image `name` of `architecture`, as the project lists it, described
    /// `description` and labelled `labels`.
    fn listed_image(
        name: &str,
        architecture: &str,
        description: Option<String>,
        labels: &[(&str, &str)],
    ) -> Image {
        Image {
            name: name.into(),
            description,
            status: Some("READY".into()),
            architecture: Some(architecture.into()),
            labels: labels
                .iter()
                .map(|&(label, value)| (label.into(), value.into()))
                .collect(),
        }
    }

    // A boot image is the locket's where its label holds the locket's id or its description is
    // the locket's owner text, and it is labelled with no host; another locket's, or one labelled with
    // the locket's name, is not.
    #[test]
    fn an_image_is_kept_by_its_label_or_its_mark() {
        let (home, work) = (Locket::home(), Locket::work());
        let label = home.label();
        let labelled = listed_image("home-a", "ARM64", None, &[(LOCKET, &label)]);
        let described = listed_image("home-b", "ARM64", Some(home.owner()), &[]);
        assert!(kept(&labelled, &home) && kept(&described, &home));
        assert!(!kept(&labelled, &work) && !kept(&described, &work));
        let volume = listed_image(
            "home-forge-volume",
            "ARM64",
            Some(home.owner()),
            &[(LOCKET, &label), (HOST, "forge")],
        );
        let named = listed_image(
            "home-c",
            "ARM64",
            Some("locket home".into()),
            &[(LOCKET, "home")],
        );
        assert!(!kept(&volume, &home) && !kept(&named, &home));
    }

    // A new boot image replaces each other image the locket keeps of its architecture, and no
    // image of another architecture, another locket, or a volume.
    #[test]
    fn a_boot_image_supersedes_the_locket_s_others_of_its_architecture() {
        let home = Locket::home();
        let label = home.label();
        let images = [
            listed_image("home-new", "ARM64", None, &[(LOCKET, &label)]),
            listed_image("home-old", "ARM64", None, &[(LOCKET, &label)]),
            listed_image("home-older", "ARM64", Some(home.owner()), &[]),
            listed_image("home-x86", "X86_64", None, &[(LOCKET, &label)]),
            listed_image("work-old", "ARM64", Some(Locket::work().owner()), &[]),
            listed_image(
                "home-forge-volume",
                "ARM64",
                None,
                &[(LOCKET, &label), (HOST, "forge")],
            ),
        ];
        assert_eq!(
            superseded(&images, &home, "home-new", "ARM64"),
            ["home-old", "home-older"]
        );
    }

    // The locket's network is in auto mode with an MTU of 1500, and owned as the locket's; a
    // network owned by another locket is not.
    #[test]
    fn the_locket_s_network_is_auto_and_marked() {
        let home = Locket::home();
        assert_eq!(
            auto_network(&home),
            json!({
                "name": "home",
                "description": "locket 47pjoycnsrfmxikm95jh13y88e8qnhzu5kungjpxyepgt7a8krpy",
                "autoCreateSubnetworks": true,
                "mtu": 1500,
            })
        );
        let held: Network = serde_json::from_value(auto_network(&home)).expect("a network");
        assert!(networked(&held, &home));
        assert!(!networked(&held, &Locket::work()));
        assert_eq!(network(&home.name), "global/networks/home");
    }

    // A schedule's body is read back as the schedule: daily for a day, hourly otherwise.
    #[test]
    fn a_schedule_is_held_as_its_body_states_it() {
        for (every, keep) in [("1d", "14d"), ("4h", "7d"), ("1h", "1d")] {
            let snapshots = format!(r#", snapshots = {{ every = "{every}", keep = "{keep}" }}"#);
            let forge = machine("forge", &table("us-central1-a", &snapshots));
            let settings = stated(&forge).expect("the settings");
            let held = listed(&forge);
            assert_eq!(
                held.policies.iter().map(held_schedule).collect::<Vec<_>>(),
                [settings.snapshots]
            );
        }
        let home = Locket::home();
        let daily = schedule(
            &home,
            "forge",
            stated(&machine(
                "forge",
                &table(
                    "us-central1-a",
                    r#", snapshots = { every = "1d", keep = "14d" }"#,
                ),
            ))
            .expect("the settings")
            .snapshots
            .expect("a schedule"),
        );
        assert_eq!(
            daily["snapshotSchedulePolicy"]["schedule"]["dailySchedule"]["daysInCycle"],
            1
        );
        assert_eq!(
            daily["snapshotSchedulePolicy"]["retentionPolicy"]["maxRetentionDays"],
            14
        );
        assert_eq!(
            daily["snapshotSchedulePolicy"]["snapshotProperties"]["labels"],
            json!({ LOCKET: home.label(), HOST: "forge" })
        );
        assert_eq!(
            daily["description"],
            "locket 47pjoycnsrfmxikm95jh13y88e8qnhzu5kungjpxyepgt7a8krpy"
        );
    }

    #[test]
    fn names_derive_from_the_locket_and_host() {
        assert_eq!(
            image("home", &Hash([0xab; 32])),
            format!("home-{}", "ab".repeat(16))
        );
        assert_eq!(volume("home", "forge"), "home-forge-volume");
        let zone: Zone = "us-central1-a".parse().expect("a zone");
        assert_eq!(
            policy("home", "forge", &zone),
            "regions/us-central1/resourcePolicies/home-forge"
        );
        assert_eq!(disk_type("e2-standard-2"), ("pd-balanced", 10));
    }
}
