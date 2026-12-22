//! A host's machine as a Compute Engine instance: what the project has of it, and the plan that makes
//! it what the declaration wants.
//!
//! A machine is the instance `<locket>-<host>`, on the locket's network, `<locket>`. What it needs has
//! its name too: the static external address of its region, which it keeps for as long as the region is
//! the same, whatever becomes of its instance; and the firewall rule that admits the ports of the
//! declaration. Its boot disk is made from the image `<locket>-<host>-boot`, imported from an archive in
//! the staging bucket `<project>-<locket>-<host>`; both are deleted once the instance exists. Each of them
//! is the locket's by its label or its description ([`found`]).
//!
//! Its machine type, a larger disk and its ports change in place, and a stopped instance is started. An
//! instance stays in its zone and of its platform, since another would have another disk: the change is
//! refused, and nothing is deleted because a line of a file differs.

use std::collections::{BTreeMap, BTreeSet};

use infrastructure::disk::CONTENTS;
use locket::schema::declaration::{Image, Platform, Ports};
use maker::{Change, Found, Things, Whose};
use serde::{Deserialize, Serialize};

use crate::State;
use crate::settings::{Settings, Zone};

mod found;
mod make;

pub(crate) use found::{HOST, LOCKET, Listed, Locket, found};
pub(crate) use make::Making;

/// A machine that the declaration wants.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Wanted {
    /// The machine's platform.
    pub(crate) platform: Platform,
    /// The options of `machine.google-cloud`.
    pub(crate) settings: Settings,
    /// The ports admitted from any address.
    pub(crate) ports: Ports,
    /// The image its disk is made from, if it is made.
    pub(crate) image: Image,
}

/// What a project has of a host's machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Machine {
    /// Its instance.
    pub(crate) instance: Option<Instance>,
    /// The ports that its firewall rule admits, or `None` where it has no rule.
    pub(crate) ports: Option<Ports>,
    /// Each region in which its address is reserved.
    pub(crate) addresses: BTreeSet<String>,
    /// What is left of what its disk was made from.
    #[serde(default, skip_serializing_if = "Staged::is_empty")]
    pub(crate) staged: Staged,
}

/// What a machine's disk is made from, for as long as it is being made.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Staged {
    /// Whether the staging bucket exists.
    pub(crate) bucket: bool,
    /// Whether the boot image exists.
    pub(crate) image: bool,
    /// The platform of the boot image, once a disk can be made from it.
    pub(crate) ready: Option<Platform>,
}

impl Staged {
    /// Returns whether nothing is left.
    fn is_empty(&self) -> bool {
        *self == Staged::default()
    }
}

/// A machine's instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Instance {
    pub(crate) platform: Platform,
    pub(crate) zone: Zone,
    pub(crate) machine_type: String,
    /// The size of its boot disk in GiB, or `None` for the image's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) disk: Option<u64>,
    /// Whether it runs, rather than being stopped.
    pub(crate) running: bool,
}

/// One step of a change of the locket's network, or of a machine, named by its host.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    /// Makes the network.
    MakeNetwork,
    /// Deletes the network.
    DeleteNetwork,
    /// Reserves the machine's address in a region.
    Reserve { host: String, region: String },
    /// Releases the machine's address in a region.
    Release { host: String, region: String },
    /// Imports the boot image that the instance's disk is made from.
    Stage { host: String, wanted: Wanted },
    /// Deletes the staging bucket and the boot image.
    Unstage { host: String },
    /// Makes the instance, with its disk from the boot image.
    Insert { host: String, wanted: Wanted },
    /// Deletes the instance, with its disk.
    Delete { host: String, zone: Zone },
    /// Sets the machine type, for which the instance is stopped, and starts it.
    Retype {
        host: String,
        zone: Zone,
        machine_type: String,
    },
    /// Starts the instance.
    Start { host: String, zone: Zone },
    /// Grows the disk.
    Resize { host: String, zone: Zone, gib: u64 },
    /// Makes the firewall rule admit `ports`, where it `exists` or not.
    Admit {
        host: String,
        ports: Ports,
        exists: bool,
    },
    /// Deletes the firewall rule.
    Close { host: String },
}

/// Returns the name of the thing that is the machine of `host`.
pub(crate) fn thing(host: &str) -> String {
    format!("machine {host}")
}

/// The thing that is the locket's network. A locket has one in a project.
pub(crate) const NETWORK: &str = "network";

/// Returns the changes that turn what a project has, `found`, into the machines `wanted` of its hosts: the
/// network before the first machine, and gone after the last.
pub(crate) fn plan(wanted: &BTreeMap<String, Wanted>, found: &Things<State>) -> Vec<Change<Step>> {
    let mut changes = Vec::new();
    let network = found.contains_key(NETWORK);
    let foreign = found
        .get(NETWORK)
        .is_some_and(|network| network.whose != Whose::Ours);
    if !wanted.is_empty() && !network {
        changes.push(Change::to(
            NETWORK,
            &State::Network,
            vec![Step::MakeNetwork],
        ));
    }
    let nothing = Machine::default();
    for (host, wanted) in wanted {
        let has = match found.get(&thing(host)) {
            Some(Found {
                state: State::Machine(machine),
                ..
            }) => machine,
            _ => &nothing,
        };
        let change = change(host, wanted, has);
        changes.extend(change.map(|change| match foreign {
            true => {
                change.refused("the project's network of the locket's name is not this locket's")
            }
            false => change,
        }));
    }
    for (name, found) in found {
        let State::Machine(machine) = &found.state else {
            continue;
        };
        let host = name.strip_prefix("machine ").unwrap_or(name);
        if !wanted.contains_key(host) {
            let change = Change::delete(name, deletion(host, machine));
            changes.push(match machine.instance {
                Some(_) => change.losing(CONTENTS),
                None => change,
            });
        }
    }
    if wanted.is_empty() && network {
        changes.push(Change::delete(NETWORK, vec![Step::DeleteNetwork]));
    }
    changes
}

/// Returns the change that turns `has`, what a project has of the machine of `host`, into `wanted`, or `None`
/// where it is as wanted.
fn change(host: &str, wanted: &Wanted, has: &Machine) -> Option<Change<Step>> {
    let host = host.to_owned();
    let Settings {
        zone,
        machine_type,
        disk,
    } = &wanted.settings;
    let region = zone.region().to_owned();
    let had = has.instance.as_ref();
    let to = Machine {
        instance: Some(Instance {
            platform: wanted.platform,
            zone: zone.clone(),
            machine_type: machine_type.clone(),
            // A disk whose size is not configured keeps the one it has.
            disk: disk.or(had.and_then(|had| had.disk)),
            running: true,
        }),
        ports: (!wanted.ports.is_empty()).then(|| wanted.ports.clone()),
        addresses: [region.clone()].into(),
        staged: Staged::default(),
    };
    if *has == to {
        return None;
    }
    if let Some(why) = had.and_then(|had| unchangeable(had, wanted)) {
        return Some(Change::to(thing(&host), &State::Machine(to), Vec::new()).refused(why));
    }
    let mut steps = Vec::new();
    if !has.addresses.contains(&region) {
        let (host, region) = (host.clone(), region.clone());
        steps.push(Step::Reserve { host, region });
    }
    if let Some(had) = had {
        let (host, zone) = (host.clone(), zone.clone());
        if had.machine_type != *machine_type {
            let machine_type = machine_type.clone();
            steps.push(Step::Retype {
                host: host.clone(),
                zone: zone.clone(),
                machine_type,
            });
        } else if !had.running {
            steps.push(Step::Start {
                host: host.clone(),
                zone: zone.clone(),
            });
        }
        if let Some(gib) = disk.filter(|_| had.disk != *disk) {
            steps.push(Step::Resize { host, zone, gib });
        }
    } else {
        if has.staged.ready != Some(wanted.platform) {
            steps.push(Step::Stage {
                host: host.clone(),
                wanted: wanted.clone(),
            });
        }
        steps.push(Step::Insert {
            host: host.clone(),
            wanted: wanted.clone(),
        });
    }
    if had.is_none() || !has.staged.is_empty() {
        steps.push(Step::Unstage { host: host.clone() });
    }
    match &to.ports {
        ports if *ports == has.ports => {}
        Some(ports) => steps.push(Step::Admit {
            host: host.clone(),
            ports: ports.clone(),
            exists: has.ports.is_some(),
        }),
        None => steps.push(Step::Close { host: host.clone() }),
    }
    let elsewhere = has.addresses.iter().filter(|other| **other != region);
    steps.extend(elsewhere.map(|region| Step::Release {
        host: host.clone(),
        region: region.clone(),
    }));
    Some(Change::to(thing(&host), &State::Machine(to), steps))
}

/// Returns the steps that delete `machine`, all that a project has of the machine of `host`.
fn deletion(host: &str, machine: &Machine) -> Vec<Step> {
    let host = || host.to_owned();
    let mut steps = Vec::new();
    if let Some(instance) = &machine.instance {
        let zone = instance.zone.clone();
        steps.push(Step::Delete { host: host(), zone });
    }
    if !machine.staged.is_empty() {
        steps.push(Step::Unstage { host: host() });
    }
    if machine.ports.is_some() {
        steps.push(Step::Close { host: host() });
    }
    let addresses = machine.addresses.iter().cloned();
    steps.extend(addresses.map(|region| Step::Release {
        host: host(),
        region,
    }));
    steps
}

/// The machine series whose disks are Hyperdisk, which have no Persistent Disk.
const HYPERDISK: [&str; 9] = ["c4", "c4a", "c4d", "n4", "n4a", "n4d", "m4", "x4", "h4d"];

/// Returns the type of the boot disk of an instance of `machine_type`.
pub(crate) fn disk_type(machine_type: &str) -> &'static str {
    let series = machine_type.split('-').next().unwrap_or_default();
    if HYPERDISK.contains(&series) {
        "hyperdisk-balanced"
    } else {
        "pd-balanced"
    }
}

/// Returns why the instance `had` cannot become `wanted` with the disk it has, if it cannot: it is in another
/// zone or of another platform, its disk would shrink, or its new machine type takes another type of disk.
fn unchangeable(had: &Instance, wanted: &Wanted) -> Option<String> {
    let settings = &wanted.settings;
    let again = "remove the host, deploy, and add it again: the disk is deleted then";
    if had.zone != settings.zone {
        let (from, to) = (&had.zone, &settings.zone);
        return Some(format!(
            "the machine is in zone {from}; to move it to {to}, {again}"
        ));
    }
    if had.platform != wanted.platform {
        let (from, to) = (had.platform, wanted.platform);
        return Some(format!(
            "the machine is of platform {from}; to make it one of {to}, {again}"
        ));
    }
    if let (Some(from), Some(to)) = (had.disk, settings.disk)
        && to < from
    {
        return Some(format!(
            "its disk of {from} GiB does not shrink to {to} GiB"
        ));
    }
    let (from, to) = (&had.machine_type, &settings.machine_type);
    let (disk, takes) = (disk_type(from), disk_type(to));
    (disk != takes)
        .then(|| format!("its disk is {disk}, as `{from}` takes, and `{to}` takes {takes}"))
}

#[cfg(test)]
mod tests {
    use locket::schema::declaration::Digest;
    use locket::schema::identity::{Name, Root, Seed};
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    use super::*;

    /// The host of each test's machine.
    const FORGE: &str = "forge";

    /// Returns the locket `test`.
    fn locket() -> Locket {
        let root = Seed::<Root>::from_hex(&"07".repeat(32)).expect("a seed");
        let name = Name::from_static("test");
        Locket {
            name: name.to_string(),
            id: root.child(&name).id(),
        }
    }

    /// Returns the machine of [`FORGE`] as declared, with `settings` over those it was made with.
    fn wanted(settings: Value) -> BTreeMap<String, Wanted> {
        let mut all = json!({
            "zone": "us-central1-a",
            "machine-type": "c4a-standard-1",
            "disk": "50GiB",
        });
        let over = settings.as_object().expect("settings").clone();
        all.as_object_mut().expect("settings").extend(over);
        let wanted = Wanted {
            platform: Platform::Aarch64Linux,
            settings: serde_json::from_value(all).expect("a machine's settings"),
            ports: Ports {
                tcp: [80, 443].into(),
                udp: [443].into(),
            },
            image: Image {
                url: "https://images.example.org/base.raw.zst".to_owned(),
                digest: Digest([7; 32]),
            },
        };
        [(FORGE.to_owned(), wanted)].into()
    }

    /// Returns `value` as Google's API lists it.
    fn listed<T: DeserializeOwned>(value: Value) -> Vec<T> {
        vec![serde_json::from_value(value).expect("a resource")]
    }

    /// Returns the project of an older locket that has made the machine of [`FORGE`], as Google lists
    /// it: its instance, address, rule and network, and the snapshot schedule that is not read.
    fn project() -> Listed {
        let locket = locket();
        let compute = "https://www.googleapis.com/compute/v1/projects/acme";
        let zone = format!("{compute}/zones/us-central1-a");
        let labels = json!({
            "locket": locket.id.to_z32(),
            "locket-host": FORGE,
            "locket-platform": "aarch64-linux",
        });
        Listed {
            project: "acme".to_owned(),
            instances: listed(json!({
                "name": "test-forge",
                "zone": zone,
                "machineType": format!("{zone}/machineTypes/c4a-standard-1"),
                "status": "RUNNING",
                "labels": labels,
                "disks": [{
                    "boot": true,
                    "source": format!("{zone}/disks/test-forge"),
                    "diskSizeGb": "50",
                }],
            })),
            firewalls: listed(json!({
                "name": "test-forge",
                "description": locket.owner(),
                "allowed": [
                    { "IPProtocol": "tcp", "ports": ["80", "443"] },
                    { "IPProtocol": "udp", "ports": ["443"] },
                ],
            })),
            addresses: listed(json!({
                "name": "test-forge",
                "description": locket.owner(),
                "address": "203.0.113.7",
                "region": format!("{compute}/regions/us-central1"),
            })),
            networks: listed(json!({ "name": "test", "description": locket.owner() })),
            ..Listed::default()
        }
    }

    /// Returns the plan of `wanted` in `project`.
    fn planned(wanted: &BTreeMap<String, Wanted>, project: &Listed) -> Vec<Change<Step>> {
        plan(wanted, &found(project, &locket(), wanted.keys()))
    }

    /// Returns the steps of the one change of `changes`, of the machine of [`FORGE`], each by its name alone.
    fn steps(changes: Vec<Change<Step>>) -> Result<Vec<String>, String> {
        let [change] = <[_; 1]>::try_from(changes).expect("one change");
        assert_eq!(change.thing, "machine forge");
        let name = |step: &Step| {
            let step = format!("{step:?}");
            step.split(' ').next().unwrap_or_default().to_owned()
        };
        change.steps.map(|steps| steps.iter().map(name).collect())
    }

    #[test]
    fn a_machine_that_an_earlier_locket_made_is_left_as_it_is() {
        assert_eq!(planned(&wanted(json!({})), &project()), []);
        // Its disk keeps its size where none is configured.
        assert_eq!(planned(&wanted(json!({ "disk": null })), &project()), []);
    }

    #[test]
    fn a_missing_machine_is_made_with_its_network_first() {
        let mut changes = planned(&wanted(json!({})), &Listed::default());
        let network = changes.remove(0);
        assert_eq!(
            (&*network.thing, network.steps),
            (NETWORK, Ok(vec![Step::MakeNetwork]))
        );
        let expected = ["Reserve", "Stage", "Insert", "Unstage", "Admit"].map(str::to_owned);
        assert_eq!(steps(changes), Ok(expected.to_vec()));
    }

    #[test]
    fn a_machine_whose_making_was_cut_short_is_completed() {
        let locket = locket();
        let mut project = project();
        project.instances.clear();
        project.firewalls.clear();
        project.images = listed(json!({
            "name": "test-forge-boot",
            "labels": { "locket": locket.label() },
            "architecture": "ARM64",
            "status": "READY",
        }));
        project.buckets = listed(json!({
            "name": "acme-test-forge",
            "location": "US-CENTRAL1",
            "storageClass": "STANDARD",
            "labels": { "locket": locket.label(), "locket-host": FORGE },
        }));
        let expected = ["Insert", "Unstage", "Admit"].map(str::to_owned);
        assert_eq!(
            steps(planned(&wanted(json!({})), &project)),
            Ok(expected.to_vec())
        );
        project.images[0].status = Some("PENDING".to_owned());
        let expected = ["Stage", "Insert", "Unstage", "Admit"].map(str::to_owned);
        assert_eq!(
            steps(planned(&wanted(json!({})), &project)),
            Ok(expected.to_vec())
        );
    }

    #[test]
    fn a_machine_type_and_a_larger_disk_change_in_place() {
        let larger = wanted(json!({ "machine-type": "c4a-standard-4", "disk": "80GiB" }));
        let changes = planned(&larger, &project());
        assert_eq!(
            steps(changes),
            Ok(vec!["Retype".to_owned(), "Resize".to_owned()])
        );
    }

    #[test]
    fn a_stopped_machine_is_started() {
        let mut project = project();
        project.instances[0].status = "TERMINATED".to_owned();
        assert_eq!(
            steps(planned(&wanted(json!({})), &project)),
            Ok(vec!["Start".to_owned()])
        );
    }

    #[test]
    fn a_machine_whose_disk_would_shrink_or_change_its_type_is_refused() {
        for settings in [
            json!({ "disk": "20GiB" }),
            json!({ "machine-type": "e2-medium" }),
        ] {
            assert!(steps(planned(&wanted(settings), &project())).is_err());
        }
    }

    #[test]
    fn a_machine_that_would_change_its_zone_or_its_platform_is_refused_with_what_a_person_does() {
        let again = "remove the host, deploy, and add it again: the disk is deleted then";
        let moved = wanted(json!({ "zone": "europe-west1-b" }));
        let why =
            format!("the machine is in zone us-central1-a; to move it to europe-west1-b, {again}");
        assert_eq!(steps(planned(&moved, &project())), Err(why));
        let mut other = wanted(json!({}));
        for machine in other.values_mut() {
            machine.platform = Platform::X8664Linux;
        }
        let why = format!(
            "the machine is of platform aarch64-linux; to make it one of x86_64-linux, {again}"
        );
        assert_eq!(steps(planned(&other, &project())), Err(why));
    }

    #[test]
    fn a_machine_that_is_no_longer_declared_is_deleted_and_its_network_last() {
        let mut changes = planned(&BTreeMap::new(), &project());
        let network = changes.pop().expect("a change");
        assert_eq!(
            (&*network.thing, network.steps),
            (NETWORK, Ok(vec![Step::DeleteNetwork]))
        );
        assert_eq!(changes[0].to, None);
        assert_eq!(changes[0].loses.as_deref(), Some(CONTENTS));
        let expected = ["Delete", "Close", "Release"].map(str::to_owned);
        assert_eq!(steps(changes), Ok(expected.to_vec()));
    }

    #[test]
    fn what_has_a_machines_name_and_not_the_lockets_mark_is_someone_elses() {
        let mut project = project();
        project.firewalls[0].description = None;
        let wanted = wanted(json!({}));
        let things = found(&project, &locket(), wanted.keys());
        assert_eq!(things["machine forge"].whose, Whose::Theirs);
        // Of a machine that is not wanted, only what is the locket's is read.
        let things = found(&project, &locket(), []);
        assert_eq!(things["machine forge"].whose, Whose::Ours);
    }
}
