//! A host's machine as a Compute Engine instance, and the plan that makes it what the declaration wants.
//!
//! A machine is the instance `<locket>-<host>` on the locket's network, `<locket>`, with a static address
//! and a firewall rule of its own name. Its boot disk is made from the image `<locket>-<host>-boot`,
//! imported from an archive in the staging bucket `<project>-<locket>-<host>`; both are deleted once the
//! instance exists. What would need another disk, as another zone or platform does, is refused: a line of a
//! file deletes nothing.

use std::collections::{BTreeMap, BTreeSet};

use controller::{Change, Found, Things, Whose};
use locket::schema::declaration::{Image, Platform, Ports};
use provider::disk::CONTENTS;
use serde::Serialize;

use crate::State;
use crate::settings::{Settings, Zone};

mod found;
mod make;

pub(crate) use found::{HOST, LOCKET, Listed, Locket, found};
pub(crate) use make::Making;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Wanted {
    pub(crate) platform: Platform,
    pub(crate) settings: Settings,
    /// The ports admitted from any address.
    pub(crate) ports: Ports,
    /// The image its disk is made from, if it is made.
    pub(crate) image: Image,
    /// Whether it is the locket's builder, on which this controller runs.
    pub(crate) builder: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Machine {
    pub(crate) instance: Option<Instance>,
    /// The ports that its firewall rule admits, or `None` where it has no rule.
    pub(crate) ports: Option<Ports>,
    /// Each region in which its address is reserved.
    pub(crate) addresses: BTreeSet<String>,
    /// What is left of what its disk was made from.
    #[serde(default, skip_serializing_if = "Staged::is_empty")]
    pub(crate) staged: Staged,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Staged {
    pub(crate) bucket: bool,
    pub(crate) image: bool,
    /// The platform of the boot image, once a disk can be made from it.
    pub(crate) ready: Option<Platform>,
}

impl Staged {
    fn is_empty(&self) -> bool {
        *self == Staged::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Instance {
    pub(crate) platform: Platform,
    pub(crate) zone: Zone,
    pub(crate) machine_type: String,
    /// The size of its boot disk in GiB, or `None` for the image's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) disk: Option<u64>,
    /// Whether it is not stopped.
    pub(crate) running: bool,
}

/// One step of a change of the locket's network, or of the machine of a host.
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

pub(crate) fn thing(host: &str) -> String {
    format!("machine {host}")
}

/// The name of the network as a thing.
pub(crate) const NETWORK: &str = "network";

/// Returns the changes that turn `found` into the machines `wanted`: the network before the first, and gone
/// after the last. A wanted machine that is somebody else's is one of them however it is, as it is refused then.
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
        let (has, theirs) = match found.get(&thing(host)) {
            Some(Found {
                state: State::Machine(machine),
                whose,
                ..
            }) => (machine, *whose != Whose::Ours),
            _ => (&nothing, false),
        };
        let same = || Change::to(thing(host), &State::Machine(has.clone()), Vec::new());
        let change = change(host, wanted, has).or_else(|| theirs.then(same));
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
    let retyped = had.is_some_and(|had| had.running && had.machine_type != *machine_type);
    let restarts = retyped.then(|| "its machine type changes".to_owned());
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
    Some(Change::to(thing(&host), &State::Machine(to), steps).restarting(restarts))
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

pub(crate) fn disk_type(machine_type: &str) -> &'static str {
    let series = machine_type.split('-').next().unwrap_or_default();
    if HYPERDISK.contains(&series) {
        "hyperdisk-balanced"
    } else {
        "pd-balanced"
    }
}

/// Returns why the instance `had` cannot become `wanted` with the disk it has, if it cannot.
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
    if wanted.builder && from != to {
        return Some(format!(
            "the machine is the locket's builder, and once it is stopped nothing starts it again; move \
             `builder` to another host, deploy, and then make it a {to}"
        ));
    }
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

    fn locket() -> Locket {
        let root = Seed::<Root>::from_hex(&"07".repeat(32)).expect("a seed");
        let name = Name::from_static("test");
        Locket {
            name: name.to_string(),
            id: root.child(&name).id(),
        }
    }

    /// Returns the machine of `host` as declared, with `settings` over those it was made with.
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
            builder: false,
        };
        [("host".to_owned(), wanted)].into()
    }

    /// Returns `value` as Google's API lists it.
    fn listed<T: DeserializeOwned>(value: Value) -> Vec<T> {
        vec![serde_json::from_value(value).expect("a resource")]
    }

    /// Returns a project with the machine of `host` and its network, as Google lists it.
    fn project() -> Listed {
        let locket = locket();
        let compute = "https://www.googleapis.com/compute/v1/projects/project";
        let zone = format!("{compute}/zones/us-central1-a");
        Listed {
            project: "project".to_owned(),
            instances: listed(json!({
                "name": "test-host",
                "zone": zone,
                "machineType": format!("{zone}/machineTypes/c4a-standard-1"),
                "status": "RUNNING",
                "labels": {
                    "locket": locket.id.to_z32(),
                    "locket-host": "host",
                    "locket-platform": "aarch64-linux",
                },
                "disks": [{ "boot": true, "diskSizeGb": "50" }],
            })),
            firewalls: listed(json!({
                "name": "test-host",
                "description": locket.owner(),
                "allowed": [
                    { "IPProtocol": "tcp", "ports": ["80", "443"] },
                    { "IPProtocol": "udp", "ports": ["443"] },
                ],
            })),
            addresses: listed(json!({
                "name": "test-host",
                "description": locket.owner(),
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

    /// Returns the steps, each by its name alone, that make of the machine of `project` one with `settings`.
    fn steps(settings: Value, project: &Listed) -> Result<Vec<String>, String> {
        let changes = planned(&wanted(settings), project);
        let [change] = <[_; 1]>::try_from(changes).expect("one change");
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
    fn a_machine_that_another_locket_made_is_not_taken_for_the_one_that_is_wanted() {
        let mut project = project();
        let labels = &mut project.instances[0].labels;
        labels.insert(LOCKET.to_owned(), "another".to_owned());
        assert_eq!(steps(json!({}), &project), Ok(Vec::new()));
    }

    #[test]
    fn a_machine_changes_in_place_and_is_started_where_it_is_stopped() {
        let larger = json!({ "machine-type": "c4a-standard-4", "disk": "80GiB" });
        let expected = ["Retype", "Resize"].map(str::to_owned);
        assert_eq!(steps(larger, &project()), Ok(expected.to_vec()));
        let mut stopped = project();
        stopped.instances[0].status = "TERMINATED".to_owned();
        assert_eq!(steps(json!({}), &stopped), Ok(vec!["Start".to_owned()]));
    }

    #[test]
    fn a_machine_that_would_need_another_disk_is_refused() {
        for settings in [
            json!({ "disk": "20GiB" }),
            json!({ "machine-type": "e2-medium" }),
            json!({ "zone": "europe-west1-b" }),
        ] {
            assert!(steps(settings.clone(), &project()).is_err(), "{settings}");
        }
        let mut other = project();
        let labels = &mut other.instances[0].labels;
        labels.insert("locket-platform".to_owned(), "x86_64-linux".to_owned());
        assert!(steps(json!({}), &other).is_err());
    }

    #[test]
    fn the_builder_does_not_stop_itself_for_another_machine_type() {
        let larger = json!({ "machine-type": "c4a-standard-4", "disk": "80GiB" });
        for settings in [json!({}), json!({ "disk": "80GiB" }), larger] {
            let other = settings.get("machine-type").is_some();
            let mut wanted = wanted(settings);
            wanted.values_mut().for_each(|wanted| wanted.builder = true);
            let changes = planned(&wanted, &project());
            assert_eq!(changes.iter().any(|change| change.steps.is_err()), other);
        }
    }

    #[test]
    fn the_network_goes_after_the_last_machine() {
        let changes = planned(&BTreeMap::new(), &project()).into_iter();
        let things: Vec<String> = changes.map(|change| change.thing).collect();
        assert_eq!(things, ["machine host", NETWORK]);
    }

    #[test]
    fn what_has_a_machines_name_and_not_the_lockets_mark_is_someone_elses() {
        let mut project = project();
        project.firewalls[0].description = None;
        let things = found(&project, &locket(), &["host".to_owned()]);
        assert_eq!(things["machine host"].whose, Whose::Theirs);
        // Of a machine that is not wanted, only what is the locket's is read.
        let things = found(&project, &locket(), []);
        assert_eq!(things["machine host"].whose, Whose::Ours);
    }
}
