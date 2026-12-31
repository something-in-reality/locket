//! The provider of machines, their disks and addresses, firewall rules and buckets in a project of
//! [Google Cloud](https://docs.cloud.google.com/compute/docs/reference/rest/v1).

use std::collections::BTreeMap;

use locket_provider::{Kind, Resource, Stop, Vendor, added};
use serde::Deserialize;
use serde_json::{Map, Value, json};

locket_provider::component!(crate::provide, compute, iam, storage);

/// The declared state of a project, as `google-cloud` in the configuration has it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    #[serde(rename = "project")]
    id: String,
    /// The zone of the machines.
    zone: String,
    /// The image of a new disk.
    image: String,
    #[serde(default)]
    machines: BTreeMap<String, Machine>,
    /// The other buckets than that of the log, with the fields of the API.
    #[serde(default)]
    buckets: BTreeMap<String, Map<String, Value>>,
    /// The bucket of the log, if it is in one.
    log: Option<String>,
    /// The hosts that serve the log.
    log_hosts: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Machine {
    /// The name of the machine and of what belongs to it, by default that of the host.
    name: Option<String>,
    /// The machine type, such as `c4a-standard-1`.
    #[serde(rename = "type")]
    ty: String,
    /// The size of the disk in GiB.
    disk: u64,
    /// The number of days for which the snapshot of each day is kept, or 0 for none, as a new
    /// machine has it by default.
    snapshots: Option<u32>,
    /// The protocols and ports that reach the machine, with the fields of a firewall rule. All reach
    /// a new machine by default.
    allowed: Option<Vec<Value>>,
}

/// What the project contains.
struct Present {
    buckets: Kind,
    firewalls: Kind,
    machines: Kind,
    disks: Kind,
    addresses: Kind,
    schedules: Kind,
    /// The policy of the bucket of the log, if there are machines.
    policy: Value,
}

const BUCKETS: &str = "storage/storage/v1/b";
const POLICY: &str = "iam?optionsRequestedPolicyVersion=3";
const ROLE: &str = "roles/storage.objectUser";

/// Makes the resources of a project the declared ones.
///
/// # Errors
///
/// Returns why it can't continue.
pub fn provide(of: &Project, vendor: &mut Vendor) -> Result<(), Stop> {
    let machines = of.machines.iter();
    let machines = machines.map(|(host, it)| (it.name.as_deref().unwrap_or(host), (host, it)));
    let machines: BTreeMap<&str, _> = machines.collect();
    if machines.len() < of.machines.len() {
        return failed("two of `machines` have the same name".into());
    }
    vendor.unfinished = |answer| {
        // https://docs.cloud.google.com/compute/docs/reference/rest/v1/zoneOperations/wait
        let is_running = answer["kind"] == "compute#operation" && answer["status"] != "DONE";
        is_running.then(|| format!("{}/wait", target(answer)))
    };
    let present = present(vendor, of)?;

    // Without an object in its storage, the log has never been opened.
    let mut is_new = false;
    let is_missing = |name: &&str| !present.machines.present.contains_key(*name);
    if let Some(log) = of.log.as_ref().filter(|_| machines.keys().any(is_missing)) {
        let objects = vendor.get(&format!("{BUCKETS}/{log}/o?maxResults=1"))?;
        is_new = objects["items"].is_null() && objects["nextPageToken"].is_null();
    }
    for (name, (host, machine)) in &machines {
        refuse(vendor, of, &present, (name, host, machine), is_new)?;
    }

    // r[provider.first] The log answers only when its host has a machine.
    let (first, others): (BTreeMap<_, _>, BTreeMap<_, _>) = machines
        .iter()
        .partition(|(name, (host, _))| of.log_hosts.contains(host) && is_missing(name));
    if first.is_empty() {
        vendor.hosts()?;
    }
    apply_storage(vendor, of, &present)?;
    for (name, (host, machine)) in &first {
        apply_machine(vendor, of, &present, (name, host, machine))?;
    }
    vendor.hosts()?;
    for (name, bucket) in of.buckets.iter().filter(|(name, _)| Some(*name) != of.log.as_ref()) {
        apply_bucket(vendor, of, &present, name, bucket.clone())?;
    }
    for (name, (host, machine)) in &others {
        apply_machine(vendor, of, &present, (name, host, machine))?;
    }

    // What is not declared can use everything else that is not.
    let is_declared = |name: &str| machines.contains_key(name);
    for (name, machine) in present.machines.present.iter().filter(|(name, _)| !is_declared(name)) {
        if vendor.may_delete(&format!("machine/{name}")) {
            keep_disks(vendor, name, machine, "")?;
        }
    }
    vendor.delete_others(&present.machines, |_| true, is_declared)?;
    vendor.delete_others(&present.disks, |_| true, is_declared)?;
    vendor.delete_others(&present.addresses, |_| true, is_declared)?;
    for (name, address) in present.addresses.present.iter().filter(|(name, _)| !is_declared(name)) {
        let is_free =
            address.fields["status"] == "RESERVED" || vendor.may_delete(&format!("machine/{name}"));
        if is_free && !vendor.may_delete(&format!("address/{name}")) {
            vendor.note(format!(
                "! address/{name}  has no machine: Locket makes one again for this name"
            ));
        }
    }
    let is_open =
        |name: &str| machines.get(name).is_some_and(|(_, it)| it.allowed != Some(Vec::new()));
    let has_schedule =
        |name: &str| machines.get(name).is_some_and(|(_, it)| it.snapshots != Some(0));
    // A machine without one declares that.
    let is_kept = |name: &str| !is_declared(name);
    vendor.delete_others(&present.firewalls, is_kept, is_open)?;
    vendor.delete_others(&present.schedules, is_kept, has_schedule)?;
    let is_declared = |name: &str| of.buckets.contains_key(name) || of.log.as_deref() == Some(name);
    vendor.delete_others(&present.buckets, |_| true, is_declared)
}

/// Returns what the project contains.
fn present(vendor: &mut Vendor, of: &Project) -> Result<Present, Stop> {
    let Project { id: project, zone, .. } = of;
    let region = region(of);
    let mut all = |kind, target: &str, at| {
        let mut present = BTreeMap::new();
        for fields in vendor.list(target, at)? {
            let target = self::target(&fields);
            let segments: Vec<_> = target.rsplit('/').take(4).collect();
            // A resource in another place has the place in its name.
            let name = match segments[..] {
                [name, _, place, "zones" | "regions"] if place != zone && place != region => {
                    format!("{place}/{name}")
                }
                _ => fields["name"].as_str().unwrap_or_default().to_owned(),
            };
            present.insert(name, Resource { target, fields });
        }
        Ok(Kind { name: kind, present })
    };

    let compute = format!("compute/compute/v1/projects/{project}");
    let buckets = all("bucket", &format!("{BUCKETS}?project={project}"), "/items")?;
    let firewalls = format!("{compute}/global/firewalls?maxResults=500");
    let firewalls = all("firewall", &firewalls, "/items")?;
    let mut all = |kind, name: &str, fields: &str| {
        let whole = "nextPageToken,unreachables,warning/code,items/*/warning/code";
        let fields = format!("{whole},items/*/{name}(name,selfLink,{fields})");
        all(kind, &format!("{compute}/aggregated/{name}?fields=kind,{fields}"), "/items")
    };
    // r[provider.secret] The metadata of a machine contains the credential of its host.
    let fields = "machineType,tags,disks(source,deviceName,autoDelete)";
    Ok(Present {
        buckets,
        firewalls,
        machines: all("machine", "instances", fields)?,
        disks: all("disk", "disks", "sizeGb,resourcePolicies")?,
        addresses: all("address", "addresses", "address,status")?,
        schedules: all("schedule", "resourcePolicies", "snapshotSchedulePolicy")?,
        policy: match of.log.as_ref().filter(|_| !of.machines.is_empty()) {
            Some(log) => vendor.get(&format!("{BUCKETS}/{log}/{POLICY}"))?,
            None => Value::Null,
        },
    })
}

/// Makes a bucket the declared one. Its location can't change.
fn apply_bucket(
    vendor: &mut Vendor,
    of: &Project,
    present: &Present,
    name: &str,
    mut bucket: Map<String, Value>,
) -> Result<(), Stop> {
    bucket.insert("name".into(), name.into());
    if present.buckets.present.contains_key(name) {
        bucket.remove("location");
    }
    let new = format!("{BUCKETS}?project={}", of.id);
    vendor.make(&present.buckets, name, &bucket.into(), ("POST", &new))
}

/// Makes the bucket of the log, and the access of the machines to it.
fn apply_storage(vendor: &mut Vendor, of: &Project, present: &Present) -> Result<(), Stop> {
    // The machines use the storage as this service account, and need no key.
    let accounts = format!("iam/v1/projects/{}/serviceAccounts", of.id);
    let email = email(of);
    let (member, has_machines) = (format!("serviceAccount:{email}"), !of.machines.is_empty());
    // An account that has been deleted is not a member under its own name:
    // https://docs.cloud.google.com/iam/docs/reference/rest/v1/Policy
    let mut bindings = present.policy["bindings"].as_array().into_iter().flatten();
    let is_permitted = bindings.any(|it| {
        it["role"] == ROLE
            && it["members"].as_array().is_some_and(|all| all.contains(&json!(member)))
    });
    let is_new = has_machines && !is_permitted;
    if is_new && vendor.get(&format!("{accounts}/{email}"))?.is_null() {
        let body = json!({ "accountId": "locket" });
        vendor.change("+ service-account/locket".into(), ("POST", &accounts, body))?;
    }
    let Some(name) = &of.log else { return Ok(()) };
    let mut bucket = of.buckets.get(name).cloned().unwrap_or_default();
    if !present.buckets.present.contains_key(name) {
        bucket.entry("location").or_insert(region(of).to_uppercase().into());
        let access = json!({ "uniformBucketLevelAccess": { "enabled": true } });
        bucket.entry("iamConfiguration").or_insert(access);
    }
    apply_bucket(vendor, of, present, name, bucket)?;
    if is_new { permit(vendor, name, &member) } else { Ok(()) }
}

/// Makes the machine `name` of a host and what belongs to it the declared ones.
fn apply_machine(
    vendor: &mut Vendor,
    of: &Project,
    present: &Present,
    (name, host, machine): (&str, &String, &Machine),
) -> Result<(), Stop> {
    let Project { id: project, zone, .. } = of;
    let compute = format!("compute/compute/v1/projects/{project}");
    let regional = format!("{compute}/regions/{}", region(of));
    let now = present.machines.present.get(name);
    // r[provider.repeat]
    let all = || vec![json!({ "IPProtocol": "all" })];
    let is_open = now.is_none() && !present.firewalls.present.contains_key(name);
    let allowed = machine.allowed.clone().or_else(|| is_open.then(all)).unwrap_or_default();
    if !allowed.is_empty() {
        let rule = json!({ "name": name, "targetTags": [name], "allowed": allowed });
        let new = format!("{compute}/global/firewalls");
        vendor.make(&present.firewalls, name, &rule, ("POST", &new))?;
    }
    let days = machine.snapshots.filter(|days| *days > 0);
    if let Some(days) = days {
        // The time of a schedule that exists is not declared.
        let at = "/snapshotSchedulePolicy/schedule/dailySchedule/startTime";
        let now = present.schedules.present.get(name);
        let start = now.and_then(|it| it.fields.pointer(at)?.as_str()).unwrap_or("00:00");
        let daily = json!({ "daysInCycle": 1, "startTime": start });
        let schedule = json!({ "name": name, "snapshotSchedulePolicy": {
            "schedule": { "dailySchedule": daily },
            "retentionPolicy": { "maxRetentionDays": days } } });
        let new = format!("{regional}/resourcePolicies");
        vendor.make(&present.schedules, name, &schedule, ("POST", &new))?;
    }

    if let Some(now) = now {
        if !allowed.is_empty() {
            tag(vendor, name, now)?;
        }
        keep_disks(vendor, name, now, &format!("/disks/{name}"))?;
    }
    let schedule = format!("projects/{project}/regions/{}/resourcePolicies/{name}", region(of));
    if let Some(disk) = present.disks.present.get(name) {
        apply_disk(vendor, name, disk, machine, &schedule)?;
    }
    if now.is_some() {
        return Ok(());
    }
    let new = format!("{regional}/addresses");
    vendor.make(&present.addresses, name, &json!({ "name": name }), ("POST", &new))?;
    let address = vendor.get(&format!("{new}/{name}"))?["address"].take();
    let scope = "https://www.googleapis.com/auth/devstorage.read_write";
    let mut body = json!({ "name": name, "machineType": machine_type(of, machine),
        "tags": { "items": [name] },
        "disks": [{ "boot": true, "autoDelete": false, "initializeParams": {
            "diskName": name, "sourceImage": of.image, "diskSizeGb": machine.disk.to_string(),
            "resourcePolicies": days.map(|_| schedule).as_slice() } }],
        "networkInterfaces": [{ "network": "global/networks/default",
            "accessConfigs": [{ "type": "ONE_TO_ONE_NAT", "natIP": format!("address/{name}") }] }],
        "serviceAccounts": [{ "email": email(of), "scopes": [scope] }],
        "metadata": { "items": [
            { "key": "locket", "value": format!("locket:credential/{host}") }] } });
    let new = format!("{compute}/zones/{zone}/instances");
    let line = added(&format!("machine/{name}"), &body);
    body["networkInterfaces"][0]["accessConfigs"][0]["natIP"] = address;
    vendor.change(line, ("POST", &new, body)).map(drop)
}

/// Returns an error if a machine can't become the declared one, or its host can have one elsewhere.
fn refuse(
    vendor: &Vendor,
    of: &Project,
    present: &Present,
    (name, host, machine): (&str, &String, &Machine),
    is_new: bool,
) -> Result<(), Stop> {
    // r[provider.data]
    if let Some(disk) = present.disks.present.get(name)
        && let Some(now) = disk.fields["sizeGb"].as_str().and_then(|size| size.parse::<u64>().ok())
        && machine.disk < now
    {
        return failed(format!(
            "`disk/{name}` has {now} GiB, and a disk can't become smaller than it is"
        ));
    }
    if let Some(now) = present.machines.present.get(name) {
        let ty = now.fields["machineType"].as_str().unwrap_or_default();
        if !ty.ends_with(&machine_type(of, machine)) {
            return failed(format!("`{name}` is `{ty}`: declare it so, or change it"));
        }
        return Ok(());
    }
    // r[provider.identity] r[provider.data] A machine or a disk can't move to another zone.
    let all = [&present.machines, &present.disks].into_iter().flat_map(|kind| &kind.present);
    if let Some((_, other)) = all.into_iter().find(|(it, _)| it.ends_with(&format!("/{name}"))) {
        return failed(format!("`{}` is not in the zone `{}`", other.target, of.zone));
    }
    // r[provider.identity] An address without a machine is that of one that Locket has made and the
    // user has deleted.
    let address = present.addresses.present.get(name);
    let is_new = is_new || address.is_some_and(|it| it.fields["status"] == "RESERVED");
    let is_known =
        of.log_hosts.contains(host) || vendor.hosts().is_ok_and(|hosts| hosts.contains(host));
    if !is_new && is_known {
        return failed(format!("`{host}` has a machine elsewhere: declare none in this project"));
    }
    Ok(())
}

/// Returns the end of the URL of a machine's type.
fn machine_type(of: &Project, machine: &Machine) -> String {
    format!("zones/{}/machineTypes/{}", of.zone, machine.ty)
}

/// Returns the region of the machines.
fn region(of: &Project) -> &str {
    of.zone.rsplit_once('-').map_or("", |(region, _)| region)
}

/// Returns the address of the service account of the machines.
fn email(of: &Project) -> String {
    format!("locket@{}.iam.gserviceaccount.com", of.id)
}

/// Permits `member` to read and write the objects of a bucket, whose other members remain.
fn permit(vendor: &mut Vendor, bucket: &str, member: &str) -> Result<(), Stop> {
    // Its `etag` makes a change in between an error.
    let mut policy = vendor.get(&format!("{BUCKETS}/{bucket}/{POLICY}"))?;
    let mut bindings = policy["bindings"].as_array().cloned().unwrap_or_default();
    bindings.push(json!({ "role": ROLE, "members": [member] }));
    policy["bindings"] = bindings.into();
    let path = format!("{BUCKETS}/{bucket}/iam");
    vendor.change(format!("+ access/{bucket}  {member}"), ("PUT", &path, policy)).map(drop)
}

/// Gives a machine the tag of its firewall rule.
fn tag(vendor: &mut Vendor, name: &str, machine: &Resource) -> Result<(), Stop> {
    let present = &machine.fields["tags"];
    let mut tags = present["items"].as_array().cloned().unwrap_or_default();
    if tags.iter().any(|tag| tag == name) {
        return Ok(());
    }
    tags.push(name.into());
    let line = format!("~ machine/{name}  tags {} -> {}", present["items"], json!(tags));
    let body = json!({ "items": tags, "fingerprint": present["fingerprint"] });
    vendor.change(line, ("POST", &format!("{}/setTags", machine.target), body)).map(drop)
}

/// Keeps the disks of a machine whose URL ends with `end` when the machine is deleted.
// r[provider.data]
fn keep_disks(
    vendor: &mut Vendor,
    name: &str,
    Resource { target, fields }: &Resource,
    end: &str,
) -> Result<(), Stop> {
    let has_end = |disk: &Value| disk["source"].as_str().is_some_and(|it| it.ends_with(end));
    let disks = fields["disks"].as_array().into_iter().flatten();
    for disk in disks.filter(|disk| disk["autoDelete"] == true && has_end(disk)) {
        let device = disk["deviceName"].as_str().unwrap_or_default();
        let path = format!("{target}/setDiskAutoDelete?autoDelete=false&deviceName={device}");
        let line = format!("~ machine/{name}  autoDelete of {device} true -> false");
        vendor.change(line, ("POST", &path, Value::Null))?;
    }
    Ok(())
}

/// Makes the size and the snapshots of a disk the declared ones.
// r[provider.data]
fn apply_disk(
    vendor: &mut Vendor,
    name: &str,
    Resource { target, fields }: &Resource,
    Machine { disk: size, snapshots, .. }: &Machine,
    schedule: &str,
) -> Result<(), Stop> {
    let id = format!("disk/{name}");
    let size = json!({ "sizeGb": size.to_string() });
    vendor.update(&id, fields, &size, |size| ("POST", format!("{target}/resize"), size))?;
    let Some(days) = snapshots else { return Ok(()) };
    // A disk has at most one policy.
    let old = fields["resourcePolicies"][0].as_str();
    if *days > 0 && old.is_some_and(|old| old.ends_with(schedule)) {
        return Ok(());
    }
    if let Some(old) = old {
        let body = json!({ "resourcePolicies": [old] });
        let path = format!("{target}/removeResourcePolicies");
        vendor.change(format!("~ {id}  snapshots off"), ("POST", &path, body))?;
    }
    if *days > 0 {
        let body = json!({ "resourcePolicies": [schedule] });
        let path = format!("{target}/addResourcePolicies");
        vendor.change(format!("~ {id}  snapshots schedule/{name}"), ("POST", &path, body))?;
    }
    Ok(())
}

/// Returns the target of a resource, whose URL is `selfLink`.
fn target(resource: &Value) -> String {
    let url = resource["selfLink"].as_str().unwrap_or_default();
    let path = url.splitn(4, '/').nth(3).unwrap_or_default();
    format!("{}/{path}", path.split('/').next().unwrap_or_default())
}

fn failed<T>(reason: String) -> Result<T, Stop> {
    Err(Stop::Failed(reason))
}
