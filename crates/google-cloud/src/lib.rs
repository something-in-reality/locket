//! The provider of machines, their disks and addresses, firewall rules and buckets in a project of
//! [Google Cloud](https://docs.cloud.google.com/compute/docs/reference/rest/v1).

use std::collections::BTreeMap;

use locket_provider::{Kind, Resource, Stop, Vendor};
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
    /// The number of days for which the snapshot of each day is kept, or 0 for none.
    #[serde(default)]
    snapshots: u32,
    /// The protocols and ports that reach the machine, with the fields of a firewall rule.
    #[serde(default = "all_protocols")]
    allowed: Vec<Value>,
}

fn all_protocols() -> Vec<Value> {
    vec![json!({ "IPProtocol": "all" })]
}

const BUCKETS: &str = "storage/storage/v1/b";

/// Makes the resources of a project the declared ones.
///
/// # Errors
///
/// Returns why it can't continue.
pub fn provide(of: &Project, vendor: &mut Vendor) -> Result<(), Stop> {
    let Project { id: project, zone, .. } = of;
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
    let region = zone.rsplit_once('-').map_or("", |(region, _)| region);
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
    let new_bucket = format!("{BUCKETS}?project={project}");
    let new_firewall = format!("{compute}/global/firewalls");
    let buckets = all("bucket", &new_bucket, "/items")?;
    let firewalls = all("firewall", &format!("{new_firewall}?maxResults=500"), "/items")?;
    let mut all = |kind, name: &str, fields: &str| {
        let fields = format!("nextPageToken,items/*/{name}(name,selfLink,{fields})");
        all(kind, &format!("{compute}/aggregated/{name}?fields={fields}"), "/items")
    };
    // r[provider.secret] The metadata of a machine contains the credential of its host.
    let fields = "machineType,tags,disks(source,deviceName,autoDelete)";
    let instances = all("machine", "instances", fields)?;
    let disks = all("disk", "disks", "sizeGb,resourcePolicies")?;
    let addresses = all("address", "addresses", "address,status")?;
    let schedules = all("schedule", "resourcePolicies", "snapshotSchedulePolicy")?;

    // The machines use the storage as this service account, and need no key.
    let accounts = format!("iam/v1/projects/{project}/serviceAccounts");
    let email = format!("locket@{project}.iam.gserviceaccount.com");
    if !machines.is_empty() && vendor.get(&format!("{accounts}/{email}"))?.is_null() {
        let body = json!({ "accountId": "locket" });
        vendor.change("+ service-account/locket".into(), ("POST", &accounts, body))?;
    }
    let mut declared_buckets = of.buckets.clone();
    if let Some(name) = &of.log {
        let bucket = declared_buckets.entry(name.clone()).or_default();
        bucket.entry("location").or_insert(region.to_uppercase().into());
        let access = json!({ "uniformBucketLevelAccess": { "enabled": true } });
        bucket.entry("iamConfiguration").or_insert(access);
    }
    for (name, bucket) in &mut declared_buckets {
        bucket.insert("name".into(), name.as_str().into());
        vendor.make(&buckets, name, &bucket.clone().into(), ("POST", &new_bucket))?;
    }
    let mut is_first = false;
    if let Some(bucket) = of.log.as_ref().filter(|_| !machines.is_empty()) {
        permit(vendor, bucket, &format!("serviceAccount:{email}"))?;
        let objects = vendor.get(&format!("{BUCKETS}/{bucket}/o?maxResults=1"))?;
        is_first = objects["items"][0].is_null() && objects["nextPageToken"].is_null();
    }
    let regional = format!("{compute}/regions/{region}");
    let policies = format!("{regional}/resourcePolicies");
    let is_open = |name: &str| machines.get(name).is_some_and(|(_, it)| !it.allowed.is_empty());
    let has_schedule = |name: &str| machines.get(name).is_some_and(|(_, it)| it.snapshots > 0);
    for (&name, (_, Machine { allowed, snapshots, .. })) in &machines {
        if is_open(name) {
            let rule = json!({ "name": name, "targetTags": [name], "allowed": allowed });
            vendor.make(&firewalls, name, &rule, ("POST", &new_firewall))?;
        }
        if has_schedule(name) {
            // The time of a schedule that exists is not declared.
            let at = "/snapshotSchedulePolicy/schedule/dailySchedule/startTime";
            let start = schedules.present.get(name).and_then(|it| it.fields.pointer(at)?.as_str());
            let daily = json!({ "daysInCycle": 1, "startTime": start.unwrap_or("00:00") });
            let schedule = json!({ "name": name, "snapshotSchedulePolicy": {
                "schedule": { "dailySchedule": daily },
                "retentionPolicy": { "maxRetentionDays": snapshots } } });
            vendor.make(&schedules, name, &schedule, ("POST", &policies))?;
        }
    }

    // The log answers only when its host has a machine.
    let mut names: Vec<_> = machines.iter().collect();
    names.sort_by_key(|(_, (host, _))| !of.log_hosts.contains(host));
    for (&name, &(host, Machine { ty, disk: size, .. })) in names {
        let machine_type = format!("zones/{zone}/machineTypes/{ty}");
        let schedule = has_schedule(name)
            .then(|| format!("projects/{project}/regions/{region}/resourcePolicies/{name}"));
        if let Some(present) = instances.present.get(name) {
            let now = present.fields["machineType"].as_str().unwrap_or_default();
            if !now.ends_with(&machine_type) {
                return failed(format!("`{name}` is `{now}`: declare it so, or change it"));
            }
            tag(vendor, name, present)?;
            keep_disks(vendor, name, present, &format!("/disks/{name}"))?;
        }
        if let Some(disk) = disks.present.get(name) {
            apply_disk(vendor, name, disk, *size, schedule.as_deref())?;
        }
        if instances.present.contains_key(name) {
            continue;
        }
        // r[provider.identity] r[provider.data] A machine or a disk can't move to another zone.
        let mut others = [&instances, &disks].into_iter().flat_map(|kind| {
            kind.present.iter().filter(|(it, _)| it.ends_with(&format!("/{name}")))
        });
        if let Some((_, other)) = others.next() {
            return failed(format!("`{}` is not in the zone `{zone}`", other.target));
        }
        // r[provider.identity] Without an object in its storage, the log has never been opened. An
        // address without a machine is that of one that Locket has made and the user has deleted.
        let address = addresses.present.get(name);
        let is_new = is_first || address.is_some_and(|it| it.fields["status"] == "RESERVED");
        if !is_new && (of.log_hosts.contains(host) || vendor.hosts()?.contains(host)) {
            return failed(format!(
                "`{host}` has a machine elsewhere: declare none in this project"
            ));
        }
        let new = format!("{regional}/addresses");
        vendor.make(&addresses, name, &json!({ "name": name }), ("POST", &new))?;
        let address = vendor.get(&format!("{new}/{name}"))?["address"].take();
        let scope = "https://www.googleapis.com/auth/devstorage.read_write";
        let credential = format!("locket:credential/{host}");
        let body = json!({ "name": name, "machineType": machine_type,
            "tags": { "items": [name] },
            "disks": [{ "boot": true, "autoDelete": false, "initializeParams": {
                "diskName": name, "sourceImage": of.image, "diskSizeGb": size.to_string(),
                "resourcePolicies": schedule.as_slice() } }],
            "networkInterfaces": [{ "network": "global/networks/default",
                "accessConfigs": [{ "type": "ONE_TO_ONE_NAT", "natIP": address }] }],
            "serviceAccounts": [{ "email": email, "scopes": [scope] }],
            "metadata": { "items": [{ "key": "locket", "value": credential }] } });
        let new = format!("{compute}/zones/{zone}/instances");
        vendor.make(&instances, name, &body, ("POST", &new))?;
    }

    // What is not declared can use everything else that is not.
    let is_declared = |name: &str| machines.contains_key(name);
    for (name, machine) in instances.present.iter().filter(|(name, _)| !is_declared(name)) {
        if vendor.may_delete(&format!("machine/{name}")) {
            keep_disks(vendor, name, machine, "")?;
        }
    }
    let has_machines = vendor.delete_others(&instances, true, is_declared)?;
    let has_disks = vendor.delete_others(&disks, true, is_declared)?;
    vendor.delete_others(&addresses, has_machines, is_declared)?;
    vendor.delete_others(&firewalls, has_machines, is_open)?;
    vendor.delete_others(&schedules, has_disks, has_schedule)?;
    vendor.delete_others(&buckets, true, |name| declared_buckets.contains_key(name)).map(drop)
}

/// Permits `member` to read and write the objects of a bucket, whose other members remain.
fn permit(vendor: &mut Vendor, bucket: &str, member: &str) -> Result<(), Stop> {
    let role = "roles/storage.objectUser";
    let path = format!("{BUCKETS}/{bucket}/iam");
    // Its `etag` makes a change in between an error.
    let mut policy = vendor.get(&format!("{path}?optionsRequestedPolicyVersion=3"))?;
    let mut bindings = policy["bindings"].as_array().cloned().unwrap_or_default();
    let has_member =
        |it: &Value| it["members"].as_array().is_some_and(|all| all.iter().any(|it| it == member));
    if !bindings.iter().any(|it| it["role"] == role && has_member(it)) {
        bindings.push(json!({ "role": role, "members": [member] }));
        policy["bindings"] = bindings.into();
        vendor.change(format!("+ access/{bucket}  {member}"), ("PUT", &path, policy))?;
    }
    Ok(())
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
    size: u64,
    schedule: Option<&str>,
) -> Result<(), Stop> {
    let id = format!("disk/{name}");
    let now = fields["sizeGb"].as_str().and_then(|size| size.parse().ok()).unwrap_or(size);
    if size < now {
        return failed(format!("`{id}` has {now} GiB, and a disk can't become smaller than it is"));
    }
    let size = json!({ "sizeGb": size.to_string() });
    vendor.update(&id, fields, &size, |size| ("POST", format!("{target}/resize"), size))?;
    // A disk has at most one policy.
    let old = fields["resourcePolicies"][0].as_str();
    if schedule.is_some_and(|new| old.is_some_and(|old| old.ends_with(new))) {
        return Ok(());
    }
    if let Some(old) = old {
        let body = json!({ "resourcePolicies": [old] });
        let path = format!("{target}/removeResourcePolicies");
        vendor.change(format!("~ {id}  snapshots off"), ("POST", &path, body))?;
    }
    if let Some(new) = schedule {
        let body = json!({ "resourcePolicies": [new] });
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
