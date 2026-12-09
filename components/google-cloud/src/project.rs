//! The Google Cloud project, as one request reaches it: its machines and its buckets.

use http::Method;
use locket::provider::{Bucket, Change, Machine, Outcome};
use locket::{Error, Result};
use provider::Account;
use provider::image::{self, File, Image};
use serde::de::IgnoredAny;
use serde_json::json;
use wasip3::filesystem::types::Descriptor;

use crate::archive::Archive;
use crate::client::{Client, STORAGE, Upload};
use crate::machine::{DISK, HOST, LOCKET, MACHINE_TYPE, ZONE};
use crate::snapshots::Schedule;
use crate::wire::Key;
use crate::{bucket, machine, snapshots, wire};

/// The size of an upload's chunk.
const CHUNK: usize = 32 * Upload::QUANTUM;

/// The object of a staging bucket that holds the archive of a boot image.
const BOOT: &str = "disk.tar.gz";

/// The object of a staging bucket that holds the archive of a credential's volume.
const VOLUME: &str = "volume.tar.gz";

/// The status of an image that disks may be made from.
const READY: &str = "READY";

/// The project, for one request: its client, the locket's name, and the directory of images.
#[derive(Debug)]
pub(crate) struct Project {
    client: Client,
    locket: String,
    images: String,
}

/// Returns the error of an archive that failed to write.
fn archiving(error: std::io::Error) -> Error {
    Error::Reject(format!("failed to archive a disk: {error}"))
}

/// An archive being uploaded as it is written.
#[derive(Debug)]
struct Staged {
    upload: Upload,
    archive: Archive,
}

impl Staged {
    /// Writes the disk's next `bytes`, and uploads each whole chunk of the archive.
    async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.archive.write(bytes).map_err(archiving)?;
        while self.archive.pending() > CHUNK {
            self.upload.put(self.archive.take(CHUNK), false).await?;
        }
        Ok(())
    }

    /// Ends the archive, and uploads its rest.
    async fn finish(mut self) -> Result<()> {
        let rest = self.archive.finish().map_err(archiving)?;
        self.upload.put(rest, true).await
    }
}

impl Project {
    /// Returns the project `project`, reached as the service account of `key`, for the locket
    /// `locket`, its images in the directory granted at `images`.
    pub(crate) fn new(project: String, key: Key, locket: String, images: String) -> Project {
        Project {
            client: Client::new(project, key),
            locket,
            images,
        }
    }

    /// Returns the directory of images.
    fn images(&self) -> Result<Descriptor> {
        locket::guest::filesystem::directory(&self.images)
    }

    /// Returns the staging bucket of `host`.
    fn staging(&self, host: &str) -> String {
        format!("{}-{}-{host}", self.client.project(), self.locket)
    }

    /// Begins the upload of the archive of a disk of `size` bytes as `object` of the bucket
    /// `bucket`.
    async fn stage(&self, bucket: &str, object: &str, size: u64) -> Result<Staged> {
        let archive = Archive::new(size).map_err(archiving)?;
        let upload = self
            .client
            .upload(bucket, object, crate::archive::MEDIA_TYPE)
            .await?;
        Ok(Staged { upload, archive })
    }

    /// Imports the archive `object` of the bucket `bucket` as the image `name`, labelled
    /// `labels`, booting `architecture` where one is given.
    async fn import(
        &self,
        name: &str,
        bucket: &str,
        object: &str,
        labels: serde_json::Value,
        architecture: Option<&str>,
    ) -> Result<()> {
        let mut image = json!({
            "name": name,
            "labels": labels,
            "rawDisk": { "source": format!("https://storage.googleapis.com/{bucket}/{object}") },
        });
        if let Some(architecture) = architecture {
            image["architecture"] = json!(architecture);
            image["guestOsFeatures"] = json!([{ "type": "UEFI_COMPATIBLE" }, { "type": "GVNIC" }]);
        }
        self.client
            .operate(
                Method::POST,
                &self.client.compute("global/images"),
                Some(&image),
            )
            .await
    }

    /// Returns the name of the image `machine` boots, imported through the bucket `staging`
    /// where the project holds it not ready, and each other image the locket keeps of its
    /// architecture deleted.
    async fn boot(&self, machine: &Machine, staging: &str) -> Result<String> {
        let images = self.images()?;
        let name = machine::image(&self.locket, &image::hash(&images, &machine.image).await?);
        let architecture = machine::architecture(machine.platform)?;
        let held = self.client.images().await?;
        match held.iter().find(|image| image.name == name) {
            Some(image) if image.status.as_deref() == Some(READY) => return Ok(name),
            Some(_) => {
                self.client
                    .delete(&self.client.compute(&format!("global/images/{name}")))
                    .await?
            }
            None => {}
        }
        let mut disk: Image<File> = image::open(&images, &machine.image).await?;
        let mut staged = self.stage(staging, BOOT, disk.size()).await?;
        while let Some(bytes) = disk.next().await? {
            staged.write(bytes).await?;
        }
        staged.finish().await?;
        self.import(
            &name,
            staging,
            BOOT,
            json!({ LOCKET: self.locket }),
            Some(architecture),
        )
        .await?;
        let replaced = held.iter().filter(|image| {
            image.labels.get(LOCKET) == Some(&self.locket)
                && !image.labels.contains_key(HOST)
                && image.name != name
                && image.architecture.as_deref() == Some(architecture)
        });
        for image in replaced {
            self.client
                .delete(
                    &self
                        .client
                        .compute(&format!("global/images/{}", image.name)),
                )
                .await?;
        }
        Ok(name)
    }

    /// Makes the instance of `machine` through the bucket `staging`, and returns it as the
    /// project holds it.
    async fn insert(&self, machine: &Machine, staging: &str) -> Result<wire::Instance> {
        let zone = &machine.settings[ZONE];
        let bucket = json!({
            "name": staging,
            "location": machine::region(zone),
            "labels": { LOCKET: self.locket, HOST: machine.host },
            "iamConfiguration": {
                "uniformBucketLevelAccess": { "enabled": true },
                "publicAccessPrevention": "enforced",
            },
            "softDeletePolicy": { "retentionDurationSeconds": "0" },
        });
        let buckets = format!("{STORAGE}b?project={}", self.client.project());
        let _: IgnoredAny = self
            .client
            .call(Method::POST, &buckets, Some(&bucket))
            .await?;
        let boot = self.boot(machine, staging).await?;
        let volume = machine::volume(&self.locket, &machine.host);
        let disk = provider::disk::volume(&machine.credential).map_err(archiving)?;
        let mut staged = self.stage(staging, VOLUME, disk.len() as u64).await?;
        staged.write(&disk).await?;
        staged.finish().await?;
        let labels = json!({ LOCKET: self.locket, HOST: machine.host });
        self.import(&volume, staging, VOLUME, labels, None).await?;
        let instance =
            machine::insert(machine, &self.locket, self.client.project(), &boot, &volume);
        let instances = self.client.compute(&format!("zones/{zone}/instances"));
        self.client
            .operate(Method::POST, &instances, Some(&instance))
            .await?;
        self.open(machine).await?;
        self.client
            .instance(zone, &machine::instance(&self.locket, &machine.host))
            .await
    }

    /// Returns the URL of the firewall rule of `host`.
    fn firewall(&self, host: &str) -> String {
        self.client.compute(&format!(
            "global/firewalls/{}",
            machine::instance(&self.locket, host)
        ))
    }

    /// Returns the firewall rule of `host`, where the locket made it.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the project holds a rule of its name the locket did not make.
    async fn rule(&self, host: &str) -> Result<Option<wire::Firewall>> {
        let rule: Option<wire::Firewall> = self.client.find(&self.firewall(host)).await?;
        match rule {
            Some(rule) if !machine::marked(&rule, &self.locket) => Err(Error::Reject(format!(
                "firewall rule `{}` was not made by this locket",
                rule.name
            ))),
            rule => Ok(rule),
        }
    }

    /// Makes the firewall rule of `machine` admit its ports: makes, changes or deletes it.
    async fn open(&self, machine: &Machine) -> Result<()> {
        let url = self.firewall(&machine.host);
        match (
            self.rule(&machine.host).await?,
            machine::firewall(machine, &self.locket),
        ) {
            (None, None) => Ok(()),
            (None, Some(rule)) => {
                self.client
                    .operate(
                        Method::POST,
                        &self.client.compute("global/firewalls"),
                        Some(&rule),
                    )
                    .await
            }
            (Some(_), Some(rule)) => self.client.operate(Method::PATCH, &url, Some(&rule)).await,
            (Some(_), None) => self.client.delete(&url).await,
        }
    }

    /// Deletes what making `host`'s instance staged: its credential's image, and its staging
    /// bucket with what it holds.
    async fn unstage(&self, host: &str) -> Result<()> {
        let volume = machine::volume(&self.locket, host);
        self.client
            .delete(&self.client.compute(&format!("global/images/{volume}")))
            .await?;
        let staging = self.staging(host);
        for object in [BOOT, VOLUME] {
            self.client
                .remove(&format!("{STORAGE}b/{staging}/o/{object}"))
                .await?;
        }
        self.client.remove(&format!("{STORAGE}b/{staging}")).await
    }

    /// Returns the URL of the resource policies of the region of `zone`.
    fn policies(&self, zone: &str) -> String {
        let region = machine::region(zone);
        self.client
            .compute(&format!("regions/{region}/resourcePolicies"))
    }

    /// Returns the URL of the resource policy that snapshots the boot disk of `host` in `zone`.
    fn policy(&self, host: &str, zone: &str) -> String {
        let name = machine::instance(&self.locket, host);
        format!("{}/{name}", self.policies(zone))
    }

    /// Returns the URL of the boot disk of `host` in `zone`.
    fn disk(&self, host: &str, zone: &str) -> String {
        let name = machine::instance(&self.locket, host);
        self.client.compute(&format!("zones/{zone}/disks/{name}"))
    }

    /// Returns the resource policy that snapshots the boot disk of `host` in `zone`, where the
    /// locket made it.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the project holds a policy of its name the locket did not make.
    async fn held_policy(&self, host: &str, zone: &str) -> Result<Option<wire::ResourcePolicy>> {
        let policy: Option<wire::ResourcePolicy> =
            self.client.find(&self.policy(host, zone)).await?;
        match policy {
            Some(policy) if !snapshots::marked(&policy, &self.locket) => {
                Err(Error::Reject(format!(
                    "resource policy `{}` was not made by this locket",
                    policy.name
                )))
            }
            policy => Ok(policy),
        }
    }

    /// Makes the boot disk of `host` in `zone` snapshotted on `schedule`, or not at all where it
    /// is `None`: makes or changes its resource policy and puts the disk under it, or takes the
    /// disk from under it and deletes it.
    async fn snapshot(&self, host: &str, zone: &str, schedule: Option<Schedule>) -> Result<()> {
        let name = machine::instance(&self.locket, host);
        let url = self.policy(host, zone);
        let held = self.held_policy(host, zone).await?;
        let disk = self.disk(host, zone);
        let attached = self
            .client
            .find::<wire::Disk>(&disk)
            .await?
            .map(|found| snapshots::attached(&found, &name));
        let link = json!({ "resourcePolicies": [url] });
        match schedule {
            Some(schedule) => {
                let policy = snapshots::policy(&name, host, &self.locket, schedule);
                let policies = self.policies(zone);
                match &held {
                    None => {
                        self.client
                            .operate(Method::POST, &policies, Some(&policy))
                            .await?;
                    }
                    Some(held) if Schedule::of(held) != Some(schedule) => {
                        self.client
                            .operate(Method::PATCH, &url, Some(&policy))
                            .await?;
                    }
                    Some(_) => {}
                }
                if attached == Some(false) {
                    let add = format!("{disk}/addResourcePolicies");
                    self.client.operate(Method::POST, &add, Some(&link)).await?;
                }
            }
            None => {
                if attached == Some(true) {
                    let remove = format!("{disk}/removeResourcePolicies");
                    self.client
                        .operate(Method::POST, &remove, Some(&link))
                        .await?;
                }
                if held.is_some() {
                    self.client.delete(&url).await?;
                }
            }
        }
        Ok(())
    }

    /// Makes `machine`, and returns it as the project holds it.
    async fn make(&self, machine: Machine) -> Result<Machine> {
        let schedule = machine::stated(&machine)?;
        self.unstage(&machine.host).await?;
        let made = self.insert(&machine, &self.staging(&machine.host)).await;
        let unstaged = self.unstage(&machine.host).await;
        let instance = made?;
        unstaged?;
        let zone = &machine.settings[ZONE];
        self.snapshot(&machine.host, zone, schedule).await?;
        self.held(&instance).await
    }

    /// Changes the machine `from` to `to`: its machine type, with the instance stopped, the
    /// size of its boot disk, which only grows, its snapshot schedule, and its ports.
    async fn change(&self, from: Machine, to: Machine) -> Result<Machine> {
        let schedule = machine::stated(&to)?;
        let host = &to.host;
        let zone = &to.settings[ZONE];
        let name = machine::instance(&self.locket, host);
        let size = |machine: &Machine| {
            machine
                .settings
                .get(DISK)
                .and_then(|disk| disk.parse::<u64>().ok())
        };
        let grown = match (size(&from), size(&to)) {
            (Some(held), Some(stated)) if stated < held => {
                return Err(Error::Reject(format!(
                    "the disk of machine `{host}` is {held} GiB, and a disk does not shrink"
                )));
            }
            (held, Some(stated)) if held != Some(stated) => Some(stated),
            _ => None,
        };
        let instance = self
            .client
            .compute(&format!("zones/{zone}/instances/{name}"));
        let machine_type = &to.settings[MACHINE_TYPE];
        if from.settings.get(MACHINE_TYPE) != Some(machine_type) {
            let set = json!({ "machineType": format!("zones/{zone}/machineTypes/{machine_type}") });
            self.client
                .operate(Method::POST, &format!("{instance}/stop"), None)
                .await?;
            self.client
                .operate(
                    Method::POST,
                    &format!("{instance}/setMachineType"),
                    Some(&set),
                )
                .await?;
            self.client
                .operate(Method::POST, &format!("{instance}/start"), None)
                .await?;
        }
        if let Some(size) = grown {
            let resize = self
                .client
                .compute(&format!("zones/{zone}/disks/{name}/resize"));
            let size = json!({ "sizeGb": size.to_string() });
            self.client
                .operate(Method::POST, &resize, Some(&size))
                .await?;
        }
        self.snapshot(host, zone, schedule).await?;
        self.open(&to).await?;
        self.held(&self.client.instance(zone, &name).await?).await
    }

    /// Returns the machine `instance` is, with the ports its firewall rule admits and the schedule
    /// its boot disk is under.
    async fn held(&self, instance: &wire::Instance) -> Result<Machine> {
        let host = instance.labels.get(HOST).map_or("", String::as_str);
        let zone = machine::last(&instance.zone);
        let rule = self.rule(host).await?;
        let disk: Option<wire::Disk> = self.client.find(&self.disk(host, zone)).await?;
        let policy = self.held_policy(host, zone).await?;
        let held = machine::held(
            instance,
            &self.locket,
            rule.as_slice(),
            disk.as_slice(),
            policy.as_slice(),
        );
        held.ok_or_else(|| {
            Error::Reject(format!(
                "instance `{}` was not made by this locket",
                instance.name
            ))
        })
    }
}

impl Project {
    /// Returns each machine the locket made, as the project holds it, with its addresses.
    ///
    /// # Errors
    ///
    /// [`Error::Retry`] where the project cannot answer now, and [`Error::Reject`] where it
    /// refuses the read.
    pub(crate) async fn machines(&self) -> Result<Vec<Machine>> {
        let instances = self.client.instances().await?;
        let firewalls = self.client.firewalls().await?;
        let disks = self.client.disks().await?;
        let policies = self.client.policies().await?;
        let held = instances.iter().filter_map(|instance| {
            machine::held(instance, &self.locket, &firewalls, &disks, &policies)
        });
        Ok(held.collect())
    }
}

impl Account<Machine> for Project {
    async fn plan(&self, stated: Vec<Machine>) -> Result<Vec<Change<Machine>>> {
        let instances = self.client.instances().await?;
        let firewalls = self.client.firewalls().await?;
        let disks = self.client.disks().await?;
        let policies = self.client.policies().await?;
        machine::plan(
            stated,
            &instances,
            &firewalls,
            &disks,
            &policies,
            &self.locket,
        )
    }

    async fn apply(&self, change: Change<Machine>) -> Result<Outcome<Machine>> {
        match change {
            Change::Create(machine) => Ok(Outcome::Made(self.make(machine).await?)),
            Change::Update { from, to } => Ok(Outcome::Made(self.change(from, to).await?)),
            Change::Delete(machine) => {
                let zone = machine.settings.get(ZONE).ok_or_else(|| {
                    Error::Reject(format!("machine `{}` states no `{ZONE}`", machine.host))
                })?;
                let name = machine::instance(&self.locket, &machine.host);
                let url = self
                    .client
                    .compute(&format!("zones/{zone}/instances/{name}"));
                if let Some(instance) = self.client.find::<wire::Instance>(&url).await? {
                    self.held(&instance).await?;
                    self.client.delete(&url).await?;
                }
                if self.rule(&machine.host).await?.is_some() {
                    self.client.delete(&self.firewall(&machine.host)).await?;
                }
                self.snapshot(&machine.host, zone, None).await?;
                Ok(Outcome::Deleted)
            }
        }
    }
}

impl Account<Bucket> for Project {
    async fn plan(&self, stated: Vec<Bucket>) -> Result<Vec<Change<Bucket>>> {
        let stated = stated
            .iter()
            .map(bucket::stated)
            .collect::<Result<Vec<_>>>()?;
        bucket::plan(stated, &self.client.buckets().await?, &self.locket)
    }

    async fn apply(&self, change: Change<Bucket>) -> Result<Outcome<Bucket>> {
        let unheld =
            |name: &str| Error::Reject(format!("bucket `{name}` was not made by this locket"));
        match change {
            Change::Create(stated) => {
                let stated = bucket::stated(&stated)?;
                let url = format!("{STORAGE}b?project={}", self.client.project());
                let body = bucket::insert(&stated, &self.locket);
                let made: wire::Bucket = self.client.call(Method::POST, &url, Some(&body)).await?;
                bucket::held(&made, &self.locket)
                    .map(Outcome::Made)
                    .ok_or_else(|| unheld(&made.name))
            }
            Change::Update { from, to } => {
                let to = bucket::stated(&to)?;
                if from.settings.get(bucket::LOCATION) != to.settings.get(bucket::LOCATION) {
                    return Err(Error::Reject(format!(
                        "bucket `{}` keeps the location it was made in",
                        to.name
                    )));
                }
                let url = format!("{STORAGE}b/{}", to.name);
                let found = self.client.find::<wire::Bucket>(&url).await?;
                found
                    .and_then(|found| bucket::held(&found, &self.locket))
                    .ok_or_else(|| unheld(&to.name))?;
                let class = json!({ "storageClass": to.settings[bucket::STORAGE_CLASS] });
                let made: wire::Bucket =
                    self.client.call(Method::PATCH, &url, Some(&class)).await?;
                bucket::held(&made, &self.locket)
                    .map(Outcome::Made)
                    .ok_or_else(|| unheld(&made.name))
            }
            Change::Delete(held) => {
                let url = format!("{STORAGE}b/{}", held.name);
                if let Some(found) = self.client.find::<wire::Bucket>(&url).await? {
                    bucket::held(&found, &self.locket).ok_or_else(|| unheld(&found.name))?;
                    self.client.remove(&url).await?;
                }
                Ok(Outcome::Deleted)
            }
        }
    }
}
