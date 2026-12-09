//! A host's machine as a Compute Engine instance: its settings, the names and labels of what
//! makes it, the instance it is held as, its creation's body, and the plan.
//!
//! A machine's settings are its `zone`, its `machine-type`, the size of its boot disk in GiB,
//! `disk`, which is its image's where none is stated, and its boot disk's snapshot schedule,
//! `snapshots.every` and `snapshots.keep` ([`snapshots`](crate::snapshots)), where it is
//! snapshotted. Its instance is `<locket>-<host>`, labelled with the locket, the host and the
//! platform, and holds the file name of its image in its metadata. Its ports are admitted from
//! anywhere by the firewall rule `<locket>-<host>`, which targets the instance's tag of that name
//! and carries the locket's mark as its description. A change of zone or platform makes a new
//! instance; its machine type, a larger disk, its schedule and its ports change in place.

use std::collections::BTreeMap;

use locket::declaration::Platform;
use locket::provider::{Change, Machine, Ports};
use locket::{Error, Hash, Result};
use serde_json::{Value, json};

use crate::snapshots::{self, EVERY, KEEP, Schedule};
use crate::wire::{Disk, Firewall, Instance, MetadataItem, ResourcePolicy};

/// The setting of the zone a machine is in.
pub(crate) const ZONE: &str = "zone";

/// The setting of a machine's machine type.
pub(crate) const MACHINE_TYPE: &str = "machine-type";

/// The setting of the size of a machine's boot disk, in GiB.
pub(crate) const DISK: &str = "disk";

/// The label of what the locket makes, holding its name.
pub(crate) const LOCKET: &str = "locket";

/// The label of an instance, and of a staging bucket, holding the host it is of.
pub(crate) const HOST: &str = "locket-host";

/// The label of an instance holding its platform.
const PLATFORM: &str = "locket-platform";

/// The metadata of an instance holding the file name of its image.
const IMAGE: &str = "locket-image";

/// The machine series whose disks are Hyperdisk, which take no Persistent Disk.
const HYPERDISK: [&str; 9] = ["c4", "c4a", "c4d", "n4", "n4a", "n4d", "m4", "x4", "h4d"];

/// Returns the name of `host`'s instance, boot disk and firewall rule in the locket `locket`:
/// `<locket>-<host>`.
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

/// Returns the region of `zone`.
pub(crate) fn region(zone: &str) -> &str {
    zone.rsplit_once('-').map_or(zone, |(region, _)| region)
}

/// Returns Compute Engine's name of `platform`'s architecture.
///
/// # Errors
///
/// [`Error::Reject`] for a platform Compute Engine does not run.
pub(crate) fn architecture(platform: Platform) -> Result<&'static str> {
    match platform {
        Platform::Aarch64Linux => Ok("ARM64"),
        Platform::X86_64Linux => Ok("X86_64"),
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

/// Checks `machine`'s settings and returns its snapshot schedule: its zone and machine type are
/// stated, its disk is a number of GiB, its schedule is one ([`Schedule::stated`]), it states no
/// other, and Compute Engine runs its platform.
///
/// # Errors
///
/// [`Error::Reject`] naming what is not.
pub(crate) fn stated(machine: &Machine) -> Result<Option<Schedule>> {
    let what = format!("machine `{}`", machine.host);
    let known = [ZONE, MACHINE_TYPE, DISK, EVERY, KEEP];
    provider::known(&machine.settings, &known, &what)?;
    for setting in [ZONE, MACHINE_TYPE] {
        if !machine.settings.contains_key(setting) {
            return Err(Error::Reject(format!("{what} states no `{setting}`")));
        }
    }
    if let Some(disk) = machine.settings.get(DISK)
        && disk.parse::<u64>().is_err()
    {
        return Err(Error::Reject(format!(
            "{what} states `disk` `{disk}`, not a number of GiB"
        )));
    }
    architecture(machine.platform)?;
    Schedule::stated(&machine.settings, &what)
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

/// Returns the ports `firewall` admits, of single ports of TCP and UDP.
fn admitted(firewall: &Firewall) -> Ports {
    let of = |protocol: &str| {
        let allowed = firewall
            .allowed
            .iter()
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

/// Returns the machine `instance` is, where the locket `locket` made it, with the ports the
/// locket's rule of `firewalls` admits it and the schedule its boot disk, of `disks`, is under, of
/// `policies`.
pub(crate) fn held(
    instance: &Instance,
    locket: &str,
    firewalls: &[Firewall],
    disks: &[Disk],
    policies: &[ResourcePolicy],
) -> Option<Machine> {
    if !ours(instance, locket) {
        return None;
    }
    let host = instance.labels.get(HOST)?.clone();
    let platform = match instance.labels.get(PLATFORM)?.as_str() {
        "aarch64-linux" => Platform::Aarch64Linux,
        "x86_64-linux" => Platform::X86_64Linux,
        _ => return None,
    };
    let image = instance
        .metadata
        .items
        .iter()
        .find(|item| item.key == IMAGE)?
        .value
        .clone();
    let mut settings = BTreeMap::from([
        (ZONE.to_owned(), last(&instance.zone).to_owned()),
        (
            MACHINE_TYPE.to_owned(),
            last(&instance.machine_type).to_owned(),
        ),
    ]);
    let boot = instance.disks.iter().find(|disk| disk.boot);
    if let Some(size) = boot.and_then(|disk| disk.disk_size_gb.clone()) {
        settings.insert(DISK.to_owned(), size);
    }
    let zone = last(&instance.zone);
    if let Some(schedule) = snapshots::held(&instance.name, zone, locket, disks, policies) {
        settings.extend(schedule.settings());
    }
    let firewall = firewalls
        .iter()
        .find(|firewall| firewall.name == instance.name && marked(firewall, locket));
    Some(Machine {
        host,
        platform,
        settings,
        image,
        credential: Vec::new(),
        addresses: addresses(instance),
        ports: firewall.map(admitted).unwrap_or_default(),
    })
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

/// Returns the changes that make a project, whose instances, firewall rules, disks and resource
/// policies are `instances`, `firewalls`, `disks` and `policies`, hold `stated`, for the locket
/// `locket`.
///
/// A held machine agrees with a stated one where it holds each stated setting but the schedule,
/// its ports, and the same schedule, or none where none is stated.
///
/// # Errors
///
/// [`Error::Reject`] where a stated machine's settings are not a machine's ([`stated`]), or the
/// project holds an instance, a firewall rule or a resource policy of its name that the locket
/// did not make.
pub(crate) fn plan(
    stated: Vec<Machine>,
    instances: &[Instance],
    firewalls: &[Firewall],
    disks: &[Disk],
    policies: &[ResourcePolicy],
    locket: &str,
) -> Result<Vec<Change<Machine>>> {
    for machine in &stated {
        self::stated(machine)?;
    }
    provider::unmarked(&stated, |machine| {
        let name = instance(locket, &machine.host);
        if instances
            .iter()
            .any(|held| held.name == name && !ours(held, locket))
        {
            return Some(format!("instance `{name}`"));
        }
        if firewalls
            .iter()
            .any(|held| held.name == name && !marked(held, locket))
        {
            return Some(format!("firewall rule `{name}`"));
        }
        policies
            .iter()
            .any(|held| held.name == name && !snapshots::marked(held, locket))
            .then(|| format!("resource policy `{name}`"))
    })?;
    let held = instances
        .iter()
        .filter_map(|instance| held(instance, locket, firewalls, disks, policies))
        .collect();
    let unscheduled = |settings: &BTreeMap<String, String>| {
        let mut settings = settings.clone();
        settings.retain(|setting, _| ![EVERY, KEEP].contains(&setting.as_str()));
        settings
    };
    let schedule = |machine: &Machine| Schedule::stated(&machine.settings, "").ok().flatten();
    Ok(provider::diff(
        stated,
        held,
        |machine| {
            (
                machine.host.clone(),
                machine.platform,
                machine.settings.get(ZONE).cloned(),
            )
        },
        |held, stated| {
            provider::holds(&held.settings, &unscheduled(&stated.settings))
                && sorted(&held.ports) == sorted(&stated.ports)
                && schedule(held) == schedule(stated)
        },
    ))
}

/// Returns the body of the creation of the instance of `machine` in the locket `locket`, its
/// boot disk made from the image `boot` and its credential's disk from the image `volume`, both
/// in `project`.
pub(crate) fn insert(
    machine: &Machine,
    locket: &str,
    project: &str,
    boot: &str,
    volume: &str,
) -> Value {
    let zone = &machine.settings[ZONE];
    let machine_type = &machine.settings[MACHINE_TYPE];
    let (disk_type, smallest) = disk_type(machine_type);
    let disk_type = format!("zones/{zone}/diskTypes/{disk_type}");
    let name = instance(locket, &machine.host);
    let mut boot = json!({
        "diskName": name,
        "diskType": disk_type,
        "sourceImage": format!("projects/{project}/global/images/{boot}"),
    });
    if let Some(size) = machine.settings.get(DISK) {
        boot["diskSizeGb"] = json!(size);
    }
    let platform = machine.platform.as_str();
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
            "accessConfigs": [{ "name": "external", "type": "ONE_TO_ONE_NAT" }],
        }],
        "shieldedInstanceConfig": { "enableSecureBoot": false },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::AggregatedInstances;

    fn machine(host: &str, settings: &[(&str, &str)]) -> Machine {
        Machine {
            host: host.into(),
            platform: Platform::Aarch64Linux,
            settings: settings
                .iter()
                .map(|(name, value)| ((*name).into(), (*value).into()))
                .collect(),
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

    /// Returns the instance Compute Engine answers for the body `insert` writes, as it lists it.
    fn listed(body: &Value, zone: &str, address: &str) -> Instance {
        let mut instance = body.clone();
        instance["zone"] = json!(format!(
            "https://www.googleapis.com/compute/v1/projects/acme/zones/{zone}"
        ));
        instance["machineType"] = json!(format!(
            "https://www.googleapis.com/compute/v1/projects/acme/{}",
            body["machineType"].as_str().expect("a machine type")
        ));
        instance["disks"][0]["diskSizeGb"] = json!("100");
        instance["networkInterfaces"][0]["networkIP"] = json!("10.128.0.2");
        instance["networkInterfaces"][0]["accessConfigs"][0]["natIP"] = json!(address);
        let page = json!({ "items": { format!("zones/{zone}"): { "instances": [instance] } } });
        let page: AggregatedInstances = serde_json::from_value(page).expect("a page");
        page.items
            .into_values()
            .next()
            .expect("a zone")
            .instances
            .remove(0)
    }

    // An instance made from a machine's body is held as that machine, with what Compute Engine
    // assigned it and no credential; another locket's instance is not held.
    #[test]
    fn an_instance_is_held_as_its_machine() {
        let forge = machine(
            "forge",
            &[
                ("zone", "us-central1-a"),
                ("machine-type", "c4a-standard-4"),
                ("disk", "100"),
            ],
        );
        let body = insert(&forge, "home", "acme", "home-abab", "home-forge-volume");
        assert_eq!(body["name"], "home-forge");
        assert_eq!(
            body["disks"][1]["initializeParams"]["diskType"],
            "zones/us-central1-a/diskTypes/hyperdisk-balanced"
        );
        assert_eq!(body["disks"][1]["initializeParams"]["diskSizeGb"], "4");
        let instance = listed(&body, "us-central1-a", "203.0.113.7");
        let firewalls = [rule(&firewall(&forge, "home").expect("a firewall rule"))];
        let held = held(&instance, "home", &firewalls, &[], &[]).expect("the locket's instance");
        assert_eq!(held.addresses, ["203.0.113.7", "10.128.0.2"]);
        assert_eq!(held.credential, b"");
        assert_eq!(
            held.ports,
            Ports {
                tcp: vec![22, 443],
                udp: Vec::new()
            }
        );
        let expected = Machine {
            ports: held.ports.clone(),
            ..forge.clone()
        };
        assert_eq!(
            Machine {
                credential: forge.credential.clone(),
                addresses: Vec::new(),
                ..held
            },
            expected
        );
        assert_eq!(super::held(&instance, "work", &firewalls, &[], &[]), None);
        assert_eq!(
            super::held(&instance, "home", &[], &[], &[]).map(|held| held.ports),
            Some(Ports::default())
        );
        let closed = Machine {
            ports: Ports::default(),
            ..forge
        };
        assert_eq!(firewall(&closed, "home"), None);
    }

    // A machine of another machine type or a larger disk is updated; of another zone, made anew.
    #[test]
    fn a_plan_updates_in_place_or_makes_anew() {
        let settings = [
            ("zone", "us-central1-a"),
            ("machine-type", "c4a-standard-4"),
        ];
        let held_forge = machine(
            "forge",
            &[
                ("zone", "us-central1-a"),
                ("machine-type", "c4a-standard-4"),
                ("disk", "100"),
            ],
        );
        let body = insert(
            &held_forge,
            "home",
            "acme",
            "home-abab",
            "home-forge-volume",
        );
        let instances = [listed(&body, "us-central1-a", "203.0.113.7")];
        let firewalls = [rule(
            &firewall(&held_forge, "home").expect("a firewall rule"),
        )];
        let planned =
            |stated: Machine| plan(vec![stated], &instances, &firewalls, &[], &[], "home");
        let as_held =
            held(&instances[0], "home", &firewalls, &[], &[]).expect("the locket's instance");
        assert_eq!(planned(machine("forge", &settings)), Ok(Vec::new()));
        let opened = Machine {
            ports: Ports {
                tcp: vec![22, 443, 80],
                udp: Vec::new(),
            },
            ..machine("forge", &settings)
        };
        assert_eq!(
            planned(opened.clone()),
            Ok(vec![Change::Update {
                from: as_held.clone(),
                to: opened
            }])
        );
        let larger = machine(
            "forge",
            &[
                ("zone", "us-central1-a"),
                ("machine-type", "c4a-standard-8"),
            ],
        );
        assert_eq!(
            planned(larger.clone()),
            Ok(vec![Change::Update {
                from: as_held.clone(),
                to: larger
            }])
        );
        let moved = machine(
            "forge",
            &[
                ("zone", "europe-west4-a"),
                ("machine-type", "c4a-standard-4"),
            ],
        );
        assert_eq!(
            planned(moved.clone()),
            Ok(vec![Change::Create(moved), Change::Delete(as_held)])
        );
        assert!(matches!(
            planned(machine("forge", &[("zone", "us-central1-a")])),
            Err(Error::Reject(_))
        ));
        let big = machine(
            "forge",
            &[("zone", "a"), ("machine-type", "b"), ("disk", "big")],
        );
        assert!(matches!(planned(big), Err(Error::Reject(_))));
    }

    // A stated machine whose instance or firewall rule the project holds without the locket's
    // label or mark is refused.
    #[test]
    fn a_plan_refuses_a_name_held_unmarked() {
        let forge = machine(
            "forge",
            &[
                ("zone", "us-central1-a"),
                ("machine-type", "c4a-standard-4"),
            ],
        );
        let body = insert(&forge, "home", "acme", "home-abab", "home-forge-volume");
        let mut theirs = listed(&body, "us-central1-a", "203.0.113.7");
        theirs.labels.clear();
        let refused = plan(vec![forge.clone()], &[theirs], &[], &[], &[], "home");
        assert!(matches!(refused, Err(Error::Reject(_))));
        let mut rule = rule(&firewall(&forge, "home").expect("a firewall rule"));
        rule.description = None;
        assert!(matches!(
            plan(vec![forge.clone()], &[], &[rule], &[], &[], "home"),
            Err(Error::Reject(_))
        ));
        let mut policy = snapshots::policy("home-forge", "forge", "home", daily());
        policy["region"] = json!("regions/us-central1");
        policy["description"] = json!("someone's");
        let policy: ResourcePolicy = serde_json::from_value(policy).expect("a policy");
        assert!(matches!(
            plan(vec![forge], &[], &[], &[], &[policy], "home"),
            Err(Error::Reject(_))
        ));
    }

    /// A schedule of a snapshot a day, each kept 14 days.
    fn daily() -> Schedule {
        Schedule {
            hours: 24,
            days: 14,
        }
    }

    // A machine whose boot disk is under the locket's policy holds its schedule: a stated schedule
    // agrees with it whichever way its periods are written, and one stated anew or no longer
    // stated changes it in place.
    #[test]
    fn a_plan_holds_a_machine_s_schedule_and_changes_it_in_place() {
        let settings = [
            ("zone", "us-central1-a"),
            ("machine-type", "c4a-standard-4"),
        ];
        let plain = machine("forge", &settings);
        let scheduled = |every: &str, keep: &str| {
            let mut stated = plain.clone();
            stated.settings.insert(EVERY.into(), every.into());
            stated.settings.insert(KEEP.into(), keep.into());
            stated
        };
        let body = insert(&plain, "home", "acme", "home-abab", "home-forge-volume");
        let instances = [listed(&body, "us-central1-a", "203.0.113.7")];
        let firewalls = [rule(&firewall(&plain, "home").expect("a firewall rule"))];
        let link = "https://www.googleapis.com/compute/v1/projects/acme/regions/us-central1/resourcePolicies/home-forge";
        let disk = Disk {
            name: "home-forge".into(),
            zone: "https://www.googleapis.com/compute/v1/projects/acme/zones/us-central1-a".into(),
            resource_policies: vec![link.into()],
        };
        let mut policy = snapshots::policy("home-forge", "forge", "home", daily());
        policy["region"] =
            json!("https://www.googleapis.com/compute/v1/projects/acme/regions/us-central1");
        let policies: [ResourcePolicy; 1] = [serde_json::from_value(policy).expect("a policy")];
        let planned = |stated: Machine, disks: &[Disk]| {
            plan(
                vec![stated],
                &instances,
                &firewalls,
                disks,
                &policies,
                "home",
            )
        };
        let disks = [disk.clone()];
        let held = held(&instances[0], "home", &firewalls, &disks, &policies);
        let held = held.expect("the locket's instance");
        assert_eq!(held.settings[EVERY], "1d");
        assert_eq!(held.settings[KEEP], "14d");
        assert_eq!(planned(scheduled("1d", "14d"), &disks), Ok(Vec::new()));
        assert_eq!(planned(scheduled("24h", "14 days"), &disks), Ok(Vec::new()));
        let weekly = scheduled("1d", "7d");
        assert_eq!(
            planned(weekly.clone(), &disks),
            Ok(vec![Change::Update {
                from: held.clone(),
                to: weekly
            }])
        );
        assert_eq!(
            planned(plain.clone(), &disks),
            Ok(vec![Change::Update {
                from: held,
                to: plain.clone()
            }])
        );
        let detached = [Disk {
            resource_policies: Vec::new(),
            ..disk
        }];
        assert_eq!(planned(plain.clone(), &detached), Ok(Vec::new()));
        assert!(matches!(
            planned(scheduled("1d", "14d"), &detached).as_deref(),
            Ok([Change::Update { .. }])
        ));
    }

    #[test]
    fn names_derive_from_the_locket_and_host() {
        assert_eq!(
            image("home", &Hash([0xab; 32])),
            format!("home-{}", "ab".repeat(16))
        );
        assert_eq!(volume("home", "forge"), "home-forge-volume");
        assert_eq!(region("us-central1-a"), "us-central1");
        assert_eq!(disk_type("e2-standard-2"), ("pd-balanced", 10));
    }
}
