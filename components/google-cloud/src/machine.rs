//! A host's machine as a Compute Engine instance: its settings, the names and labels of what
//! makes it, the instance it is held as, its creation's body, and the plan.
//!
//! A machine's settings are its `zone`, its `machine-type`, and the size of its boot disk in GiB,
//! `disk`, which is its image's where none is stated. Its instance is `<locket>-<host>`, labelled
//! with the locket, the host and the platform, and holds the file name of its image in its
//! metadata. Its ports are admitted from anywhere by the firewall rule `<locket>-<host>`, which
//! targets the instance's tag of that name and carries the locket's mark as its description. Its
//! external address is the static address `<locket>-<host>` of its zone's region, premium tier,
//! which carries the locket's mark as its description: it is reserved before the instance is
//! made and released after it is deleted, so a machine made again keeps its address. A change of
//! zone or platform replaces the instance: the old one is deleted before the new one is made, as
//! the address is on one instance at a time, and the address is kept where the region is; its
//! machine type, a larger disk and its ports change in place.

use locket::schema::provider::machine::{Change, Machine, Platform, Ports};
use locket::schema::{Error, Hash, Result};
use serde_json::{Value, json};

use crate::wire::{Address, Firewall, Instance, MetadataItem};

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

/// A machine's settings, as [`stated`] reads them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Settings<'a> {
    /// The zone it is in.
    pub(crate) zone: &'a str,
    /// Its machine type.
    pub(crate) machine_type: &'a str,
    /// The size of its boot disk in GiB, where one is stated.
    pub(crate) disk: Option<u64>,
}

/// Returns `machine`'s settings: its zone and machine type are stated, its disk is a number of
/// GiB, it states no other, and Compute Engine runs its platform.
///
/// # Errors
///
/// [`Error::Reject`] naming what is not.
pub(crate) fn stated(machine: &Machine) -> Result<Settings<'_>> {
    let what = format!("machine `{}`", machine.host);
    provider::known(&machine.settings, &[ZONE, MACHINE_TYPE, DISK], &what)?;
    let required = |setting: &str| {
        provider::setting(&machine.settings, setting)
            .ok_or_else(|| Error::Reject(format!("{what} states no `{setting}`")))
    };
    let zone = required(ZONE)?;
    let machine_type = required(MACHINE_TYPE)?;
    let disk = provider::setting(&machine.settings, DISK)
        .map(|disk| {
            disk.parse::<u64>().map_err(|_| {
                Error::Reject(format!(
                    "{what} states `disk` `{disk}`, not a number of GiB"
                ))
            })
        })
        .transpose()?;
    architecture(machine.platform)?;
    Ok(Settings {
        zone,
        machine_type,
        disk,
    })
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

/// Returns the body of the reservation of `host`'s external address in the locket `locket`.
pub(crate) fn reservation(locket: &str, host: &str) -> Value {
    json!({
        "name": instance(locket, host),
        "description": provider::mark(locket),
        "addressType": "EXTERNAL",
        "networkTier": "PREMIUM",
    })
}

/// Returns the machine `instance` is, where the locket `locket` made it, with the ports the
/// locket's rule of `firewalls` admits it.
pub(crate) fn held(instance: &Instance, locket: &str, firewalls: &[Firewall]) -> Option<Machine> {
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
    let mut settings = vec![
        (ZONE.to_owned(), last(&instance.zone).to_owned()),
        (
            MACHINE_TYPE.to_owned(),
            last(&instance.machine_type).to_owned(),
        ),
    ];
    let boot = instance.disks.iter().find(|disk| disk.boot);
    if let Some(size) = boot.and_then(|disk| disk.disk_size_gb.clone()) {
        settings.push((DISK.to_owned(), size));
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
        ports: admitted(firewall),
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

/// Returns whether the instance of `from` is replaced to make it `to`: its zone or its platform
/// differs.
pub(crate) fn replaced(from: &Machine, to: &Machine) -> bool {
    provider::setting(&from.settings, ZONE) != provider::setting(&to.settings, ZONE)
        || from.platform != to.platform
}

/// Returns the changes that make a project, whose instances, firewall rules and addresses are
/// `instances`, `firewalls` and `addresses`, hold `stated`, for the locket `locket`.
///
/// A held machine agrees with a stated one where it holds each stated setting and its ports. One
/// of the host of a stated one that does not is changed in place, or replaced where its instance
/// is ([`replaced`]).
///
/// # Errors
///
/// [`Error::Reject`] where a stated machine's settings are not a machine's ([`stated`]), or the
/// project holds an instance, a firewall rule or an address of its name that the locket did not
/// make.
pub(crate) fn plan(
    stated: Vec<Machine>,
    instances: &[Instance],
    firewalls: &[Firewall],
    addresses: &[Address],
    locket: &str,
) -> Result<Vec<Change>> {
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
        if addresses
            .iter()
            .any(|held| held.name == name && !reserved(held, locket))
        {
            return Some(format!("address `{name}`"));
        }
        firewalls
            .iter()
            .any(|held| held.name == name && !marked(held, locket))
            .then(|| format!("firewall rule `{name}`"))
    })?;
    let held = instances
        .iter()
        .filter_map(|instance| held(instance, locket, firewalls))
        .collect();
    let changes = provider::diff(
        stated,
        held,
        |machine| machine.host.clone(),
        |held, stated| {
            provider::holds(&held.settings, &stated.settings)
                && sorted(&held.ports) == sorted(&stated.ports)
                && held.platform == stated.platform
        },
    );
    let replacing = |change| match change {
        Change::Update(update) if replaced(&update.from, &update.to) => Change::Replace(update),
        change => change,
    };
    Ok(changes.into_iter().map(replacing).collect())
}

/// Returns the body of the creation of the instance of `machine` in the locket `locket`, its
/// boot disk made from the image `boot` and its credential's disk from the image `volume`, both
/// in `project`, and its external address `address`.
///
/// # Errors
///
/// [`Error::Reject`] where `machine`'s settings are not a machine's ([`stated`]).
pub(crate) fn insert(
    machine: &Machine,
    locket: &str,
    project: &str,
    boot: &str,
    volume: &str,
    address: &str,
) -> Result<Value> {
    let Settings {
        zone,
        machine_type,
        disk,
    } = stated(machine)?;
    let (disk_type, smallest) = disk_type(machine_type);
    let disk_type = format!("zones/{zone}/diskTypes/{disk_type}");
    let name = instance(locket, &machine.host);
    let mut boot = json!({
        "diskName": name,
        "diskType": disk_type,
        "sourceImage": format!("projects/{project}/global/images/{boot}"),
    });
    if let Some(size) = disk {
        boot["diskSizeGb"] = json!(size.to_string());
    }
    let platform = machine.platform.to_string();
    let image = MetadataItem {
        key: IMAGE.into(),
        value: machine.image.clone(),
    };
    Ok(json!({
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
    }))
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

    /// The ports of a machine that admits none.
    fn closed() -> Ports {
        Ports {
            tcp: Vec::new(),
            udp: Vec::new(),
        }
    }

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
        let body = insert(&forge, "home", "acme", "home-abab", VOLUME, ADDRESS).expect("a machine");
        assert_eq!(body["name"], "home-forge");
        let access = &body["networkInterfaces"][0]["accessConfigs"][0];
        assert_eq!(access["natIP"], ADDRESS);
        assert_eq!(access["networkTier"], "PREMIUM");
        assert_eq!(
            body["disks"][1]["initializeParams"]["diskType"],
            "zones/us-central1-a/diskTypes/hyperdisk-balanced"
        );
        assert_eq!(body["disks"][1]["initializeParams"]["diskSizeGb"], "4");
        let instance = listed(&body, "us-central1-a", "203.0.113.7");
        let firewalls = [rule(&firewall(&forge, "home").expect("a firewall rule"))];
        let held = held(&instance, "home", &firewalls).expect("the locket's instance");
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
        assert_eq!(super::held(&instance, "work", &firewalls), None);
        assert_eq!(
            super::held(&instance, "home", &[]).map(|held| held.ports),
            Some(closed())
        );
        let closed = Machine {
            ports: closed(),
            ..forge
        };
        assert_eq!(firewall(&closed, "home"), None);
    }

    // A machine of another machine type or a larger disk is updated in place; of another zone or
    // platform, replaced.
    #[test]
    fn a_plan_updates_in_place_or_replaces() {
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
        let body = insert(&held_forge, "home", "acme", "home-abab", VOLUME, ADDRESS);
        let instances = [listed(&body.expect("a machine"), "us-central1-a", ADDRESS)];
        let firewalls = [rule(
            &firewall(&held_forge, "home").expect("a firewall rule"),
        )];
        let planned = |stated: Machine| plan(vec![stated], &instances, &firewalls, &[], "home");
        let as_held = held(&instances[0], "home", &firewalls).expect("the locket's instance");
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
            Ok(vec![Change::Update(Update {
                from: as_held.clone(),
                to: opened
            })])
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
            Ok(vec![Change::Update(Update {
                from: as_held.clone(),
                to: larger
            })])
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
            Ok(vec![Change::Replace(Update {
                from: as_held.clone(),
                to: moved
            })])
        );
        let x86 = Machine {
            platform: Platform::X8664Linux,
            ..machine("forge", &settings)
        };
        assert_eq!(
            planned(x86.clone()),
            Ok(vec![Change::Replace(Update {
                from: as_held,
                to: x86
            })])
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

    // A stated machine whose instance, firewall rule or address the project holds without the
    // locket's label or mark is refused.
    #[test]
    fn a_plan_refuses_a_name_held_unmarked() {
        let forge = machine(
            "forge",
            &[
                ("zone", "us-central1-a"),
                ("machine-type", "c4a-standard-4"),
            ],
        );
        let body = insert(&forge, "home", "acme", "home-abab", VOLUME, ADDRESS).expect("a machine");
        let mut theirs = listed(&body, "us-central1-a", ADDRESS);
        theirs.labels.clear();
        let refused = plan(vec![forge.clone()], &[theirs], &[], &[], "home");
        assert!(matches!(refused, Err(Error::Reject(_))));
        let mut rule = rule(&firewall(&forge, "home").expect("a firewall rule"));
        rule.description = None;
        assert!(matches!(
            plan(vec![forge.clone()], &[], &[rule], &[], "home"),
            Err(Error::Reject(_))
        ));
        let mut address: Address =
            serde_json::from_value(reservation("home", "forge")).expect("an address");
        assert!(reserved(&address, "home"));
        address.description = None;
        assert!(matches!(
            plan(vec![forge], &[], &[], &[address], "home"),
            Err(Error::Reject(_))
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
