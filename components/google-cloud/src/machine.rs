//! A host's machine as a Compute Engine instance: the names and labels of what makes it, what the
//! project holds of it, its creation's body, its snapshot schedule, and the plan.
//!
//! A machine's settings are [`Settings`]: its zone, its machine type, the size of its boot disk,
//! its image's where none is stated, and its boot disk's snapshot schedule. Its instance is
//! `<locket>-<host>`, labelled with the locket, the host and the platform, and holds the file name
//! of its image in its metadata. Its ports are admitted from anywhere by the firewall rule
//! `<locket>-<host>`, which targets the instance's tag of that name and carries the locket's mark
//! as its description. Its external address is the static address `<locket>-<host>` of its zone's
//! region, premium tier, which carries the locket's mark as its description: it is reserved before
//! the instance is made and released after it is deleted, so a machine made again keeps its
//! address. Its snapshot schedule is the resource policy `<locket>-<host>` of its zone's region,
//! which carries the locket's mark as its description: it is made after the instance, attached to
//! its boot disk, and deleted after it; it snapshots from midnight UTC, labels each snapshot with
//! the locket and the host, and deletes each once it is kept its period. A change of zone or
//! platform replaces the instance: the old one is deleted before the new one is made, as the
//! address is on one instance at a time, and the address is kept where the region is; its machine
//! type, a larger disk, its snapshot schedule and its ports change in place.

use bytesize::ByteSize;
use jiff::SignedDuration;
use locket::schema::provider::machine::{Change, Machine, Platform, Ports};
use locket::schema::{Error, Hash, Result};
use serde_json::{Value, json};

use crate::settings::{Schedule, Settings, Zone};
use crate::wire::{Address, Disk, Firewall, Instance, MetadataItem, ResourcePolicy};

/// The label of what the locket makes, holding its name.
pub(crate) const LOCKET: &str = "locket";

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
}

/// Returns the name of `host`'s instance, boot disk, firewall rule, address and snapshot schedule
/// in the locket `locket`: `<locket>-<host>`.
pub(crate) fn instance(locket: &str, host: &str) -> String {
    format!("{locket}-{host}")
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
    provider::settings(machine)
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

/// Returns the body of the firewall rule that admits `machine`'s ports from anywhere, in the
/// locket `locket`, or `None` where it admits none.
pub(crate) fn firewall(machine: &Machine, locket: &str) -> Option<Value> {
    let ports = sorted(&machine.ports);
    let allowed: Vec<Value> = [("tcp", &ports.tcp), ("udp", &ports.udp)]
        .into_iter()
        .filter(|(_, ports)| !ports.is_empty())
        .map(|(protocol, ports)| {
            let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
            json!({ "IPProtocol": protocol, "ports": ports })
        })
        .collect();
    let name = instance(locket, &machine.host);
    (!allowed.is_empty()).then(|| {
        json!({
            "name": name,
            "description": provider::mark(locket),
            "network": "global/networks/default",
            "direction": "INGRESS",
            "sourceRanges": ["0.0.0.0/0"],
            "targetTags": [name],
            "allowed": allowed,
        })
    })
}

/// Returns whether the locket `locket` made `instance`: it carries the locket's label.
pub(crate) fn ours(instance: &Instance, locket: &str) -> bool {
    instance.labels.get(LOCKET).map(String::as_str) == Some(locket)
}

/// Returns whether the locket `locket` made `firewall`: it carries the locket's mark.
pub(crate) fn marked(firewall: &Firewall, locket: &str) -> bool {
    firewall.description.as_deref() == Some(provider::mark(locket).as_str())
}

/// Returns whether the locket `locket` reserved `address`: it carries the locket's mark.
pub(crate) fn reserved(address: &Address, locket: &str) -> bool {
    address.description.as_deref() == Some(provider::mark(locket).as_str())
}

/// Returns whether the locket `locket` made `policy`: it carries the locket's mark.
pub(crate) fn scheduled(policy: &ResourcePolicy, locket: &str) -> bool {
    policy.description.as_deref() == Some(provider::mark(locket).as_str())
}

/// Returns whether `policy` is attached to `disk`.
pub(crate) fn attached(disk: &Disk, policy: &ResourcePolicy) -> bool {
    let link = path(&policy.self_link);
    disk.resource_policies.iter().any(|held| path(held) == link)
}

/// Returns the body of the reservation of `host`'s external address in the locket `locket`.
pub(crate) fn reservation(locket: &str, host: &str) -> Value {
    json!({
        "name": instance(locket, host),
        "description": provider::mark(locket),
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

/// Returns the body of the creation of `host`'s snapshot schedule `schedule` in the locket
/// `locket`: marked as the locket's, its snapshots labelled with the locket and the host.
pub(crate) fn schedule(locket: &str, host: &str, schedule: Schedule) -> Value {
    let mut policy = cycle(schedule);
    policy["snapshotProperties"] = json!({ "labels": { LOCKET: locket, HOST: host } });
    json!({
        "name": instance(locket, host),
        "description": provider::mark(locket),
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

/// Returns the machine `instance` is, where the locket `locket` made it, with the ports the
/// locket's rule of `listed` admits it and the snapshot schedule of the locket's attached to its
/// boot disk.
pub(crate) fn held(instance: &Instance, locket: &str, listed: &Listed) -> Option<Machine> {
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
        .find(|firewall| firewall.name == instance.name && marked(firewall, locket));
    Some(Machine {
        host,
        platform,
        settings: provider::written(&settings),
        image,
        credential: Vec::new(),
        addresses: addresses(instance),
        ports: admitted(firewall),
    })
}

/// Returns each machine the locket `locket` made of `listed`, as the project holds it.
pub(crate) fn machines(listed: &Listed, locket: &str) -> Vec<Machine> {
    let instances = listed.instances.iter();
    instances
        .filter_map(|instance| held(instance, locket, listed))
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
    let zone = |machine: &Machine| {
        provider::settings::<Settings>(machine)
            .ok()
            .map(|settings| settings.zone)
    };
    zone(from) != zone(to) || from.platform != to.platform
}

/// Returns whether `held`, a machine the project holds, agrees with `stated`: of its platform,
/// ports, zone, machine type, snapshot schedule, and disk where one is stated.
fn agrees(held: &Machine, stated: &Machine) -> bool {
    let settings = (
        provider::settings::<Settings>(held),
        provider::settings::<Settings>(stated),
    );
    let (Ok(held_settings), Ok(settings)) = settings else {
        return false;
    };
    held.platform == stated.platform
        && sorted(&held.ports) == sorted(&stated.ports)
        && held_settings.zone == settings.zone
        && held_settings.machine_type == settings.machine_type
        && held_settings.snapshots == settings.snapshots
        && settings
            .disk
            .is_none_or(|disk| held_settings.disk == Some(disk))
}

/// Returns the changes that make a project, which holds `listed`, hold `stated`, for the locket
/// `locket`.
///
/// A held machine agrees with a stated one where it holds each stated setting and its ports. One
/// of the host of a stated one that does not is changed in place, or replaced where its instance
/// is ([`replaced`]).
///
/// # Errors
///
/// [`Error::Reject`] where a stated machine's settings are not a machine's ([`stated`]), or the
/// project holds an instance, a firewall rule, an address or a snapshot schedule of its name that
/// the locket did not make.
pub(crate) fn plan(stated: Vec<Machine>, listed: &Listed, locket: &str) -> Result<Vec<Change>> {
    for machine in &stated {
        self::stated(machine)?;
    }
    provider::unmarked(&stated, |machine| {
        let name = instance(locket, &machine.host);
        let named = |held: &str| held == name;
        if (listed.instances.iter()).any(|held| named(&held.name) && !ours(held, locket)) {
            return Some(format!("instance `{name}`"));
        }
        if (listed.addresses.iter()).any(|held| named(&held.name) && !reserved(held, locket)) {
            return Some(format!("address `{name}`"));
        }
        if (listed.policies.iter()).any(|held| named(&held.name) && !scheduled(held, locket)) {
            return Some(format!("snapshot schedule `{name}`"));
        }
        (listed.firewalls.iter())
            .any(|held| named(&held.name) && !marked(held, locket))
            .then(|| format!("firewall rule `{name}`"))
    })?;
    let changes = provider::diff(
        stated,
        machines(listed, locket),
        |machine| machine.host.clone(),
        agrees,
    );
    let replacing = |change| match change {
        Change::Update(update) if replaced(&update.from, &update.to) => Change::Replace(update),
        change => change,
    };
    Ok(changes.into_iter().map(replacing).collect())
}

/// Returns the body of the creation of the instance of `machine`, whose settings are `settings`,
/// in the locket `locket`, its boot disk made from the image `boot` and its credential's disk from
/// the image `volume`, both in `project`, and its external address `address`.
pub(crate) fn insert(
    machine: &Machine,
    settings: &Settings,
    locket: &str,
    project: &str,
    boot: &str,
    volume: &str,
    address: &str,
) -> Value {
    let (zone, machine_type) = (settings.zone.as_str(), settings.machine_type.as_str());
    let (disk_type, smallest) = disk_type(machine_type);
    let disk_type = format!("zones/{zone}/diskTypes/{disk_type}");
    let name = instance(locket, &machine.host);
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
        "labels": { LOCKET: locket, HOST: machine.host, PLATFORM: platform },
        "metadata": { "items": [image] },
        "tags": { "items": [name] },
        "disks": [
            { "boot": true, "autoDelete": true, "initializeParams": boot },
            {
                "autoDelete": true,
                "deviceName": "locket",
                "initializeParams": {
                    "diskName": self::volume(locket, &machine.host),
                    "diskType": disk_type,
                    "diskSizeGb": smallest.to_string(),
                    "sourceImage": format!("projects/{project}/global/images/{volume}"),
                },
            },
        ],
        "networkInterfaces": [{
            "network": "global/networks/default",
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
    use locket::schema::provider::machine::Update;

    use super::*;
    use crate::wire::AggregatedInstances;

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
            addresses: Vec::new(),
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

    /// Returns what the project lists once it made `machine`, its boot disk of 100 GiB, its
    /// firewall rule, and the snapshot schedule its settings state attached to its disk.
    fn listed(machine: &Machine) -> Listed {
        let settings = stated(machine).expect("a machine's settings");
        let zone = settings.zone.as_str();
        let body = insert(
            machine,
            &settings,
            "home",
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
                let mut policy = schedule("home", &machine.host, snapshots);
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
            firewalls: firewall(machine, "home")
                .map(|body| rule(&body))
                .into_iter()
                .collect(),
            addresses: Vec::new(),
            disks: vec![disk],
            policies,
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
        let body = insert(
            &forge,
            &settings,
            "home",
            "acme",
            "home-abab",
            VOLUME,
            ADDRESS,
        );
        assert_eq!(body["name"], "home-forge");
        assert_eq!(body["disks"][0]["initializeParams"]["diskSizeGb"], "100");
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
        let held = held(&instance, "home", &listed).expect("the locket's instance");
        assert_eq!(held.addresses, [ADDRESS, "10.128.0.2"]);
        assert_eq!(held.credential, b"");
        assert_eq!(
            held.ports,
            Ports {
                tcp: vec![22, 443],
                udp: Vec::new()
            }
        );
        expect_test::expect![[r#"{ zone = "us-central1-a", machine-type = "c4a-standard-4", disk = "100 GiB", snapshots = { every = "4h", keep = "14d" } }"#]]
            .assert_eq(&held.settings);
        assert_eq!(provider::settings::<Settings>(&held), Ok(settings));
        assert_eq!(super::held(&instance, "work", &listed), None);
        listed.disks[0].resource_policies.clear();
        let detached = super::held(&instance, "home", &listed).expect("the locket's instance");
        let detached: Settings = provider::settings(&detached).expect("the settings");
        assert_eq!(detached.snapshots, None);
        listed.firewalls.clear();
        assert_eq!(
            super::held(&instance, "home", &listed).map(|held| held.ports),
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
        assert_eq!(firewall(&closed, "home"), None);
    }

    // A machine of another machine type, a larger disk or another snapshot schedule is updated
    // in place; of another zone or platform, replaced; one whose settings are out of the grammar
    // is refused.
    #[test]
    fn a_plan_updates_in_place_or_replaces() {
        let snapshots = r#", snapshots = { every = "1d", keep = "14d" }"#;
        let held_forge = machine("forge", &table("us-central1-a", snapshots));
        let listed = listed(&held_forge);
        let planned = |stated: Machine| plan(vec![stated], &listed, "home");
        let as_held = held(&listed.instances[0], "home", &listed).expect("the locket's instance");
        assert_eq!(planned(held_forge.clone()), Ok(Vec::new()));
        let updated = |stated: Machine| -> Result<Vec<Change>> {
            Ok(vec![Change::Update(Update {
                from: as_held.clone(),
                to: stated,
            })])
        };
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
            Ok(vec![Change::Replace(Update {
                from: as_held.clone(),
                to: moved
            })])
        );
        let x86 = Machine {
            platform: Platform::X8664Linux,
            ..held_forge
        };
        assert_eq!(
            planned(x86.clone()),
            Ok(vec![Change::Replace(Update {
                from: as_held,
                to: x86
            })])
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
    // holds without the locket's label or mark is refused.
    #[test]
    fn a_plan_refuses_a_name_held_unmarked() {
        let snapshots = r#", snapshots = { every = "1d", keep = "14d" }"#;
        let forge = machine("forge", &table("us-central1-a", snapshots));
        let held = listed(&forge);
        let refused = |listed: Listed| {
            let planned = plan(vec![forge.clone()], &listed, "home");
            assert!(matches!(planned, Err(Error::Reject(_))), "{planned:?}");
        };
        let mut theirs = held.clone();
        theirs.instances[0].labels.clear();
        refused(theirs);
        let mut theirs = held.clone();
        theirs.firewalls[0].description = None;
        refused(theirs);
        let mut theirs = held.clone();
        theirs.policies[0].description = None;
        refused(theirs);
        let mut address: Address =
            serde_json::from_value(reservation("home", "forge")).expect("an address");
        assert!(reserved(&address, "home"));
        address.description = None;
        refused(Listed {
            addresses: vec![address],
            ..Listed::default()
        });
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
        let daily = schedule(
            "home",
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
            daily["snapshotSchedulePolicy"]["snapshotProperties"]["labels"][HOST],
            "forge"
        );
        assert_eq!(daily["description"], "locket home");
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
