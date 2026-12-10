//! The Google Cloud project, as one request reaches it: its machines and its buckets.

use http::Method;
use locket::schema::provider::Resource;
use locket::schema::provider::machine::{self as machines, Machine};
use locket::schema::{Error, Result};
use provider::image::{self, File, Image};
use provider::{Held, Kind};
use serde::de::IgnoredAny;
use serde_json::json;
use wasip3::filesystem::types::Descriptor;

use crate::archive::Archive;
use crate::bucket::Stored;
use crate::client::{Client, STORAGE, Upload};
use crate::machine::{HOST, LOCKET, Locket};
use crate::settings::{Settings, Zone};
use crate::wire::Key;
use crate::{bucket, machine, wire};

/// The size of an upload's chunk.
const CHUNK: usize = 32 * Upload::QUANTUM;

/// The object of a staging bucket that holds the archive of a boot image.
const BOOT: &str = "disk.tar.gz";

/// The object of a staging bucket that holds the archive of a credential's volume.
const VOLUME: &str = "volume.tar.gz";

/// The status of an image that disks may be made from.
const READY: &str = "READY";

/// The project, for one request: its client, the locket, and the directory of images.
#[derive(Debug)]
pub(crate) struct Project {
    client: Client,
    locket: Locket,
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
    /// Returns the project's APIs.
    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    /// Returns the locket the project's things are made for.
    pub(crate) fn locket(&self) -> &Locket {
        &self.locket
    }

    /// Returns the project's number, by which the IAM of workload identity names it.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where Resource Manager answers no project.
    pub(crate) async fn number(&self) -> Result<String> {
        let url = format!(
            "https://cloudresourcemanager.googleapis.com/v3/projects/{}",
            self.client.project()
        );
        let found: Option<serde_json::Value> = self.client.find(&url).await?;
        let name = found.as_ref().and_then(|found| found["name"].as_str());
        let number = name.and_then(|name| name.strip_prefix("projects/"));
        number.map(str::to_owned).ok_or_else(|| {
            Error::Reject(format!("project `{}` is not found", self.client.project()))
        })
    }

    /// Returns the project `project`, reached as the service account of `key`, for `locket`, its
    /// images in the directory granted at `images`.
    pub(crate) fn new(project: String, key: Key, locket: Locket, images: String) -> Project {
        Project {
            client: Client::new(project, key),
            locket,
            images,
        }
    }

    /// Returns the directory of images.
    fn images(&self) -> Result<Descriptor> {
        locket::filesystem::directory(&self.images)
    }

    /// Returns the staging bucket of `host`.
    fn staging(&self, host: &str) -> String {
        format!("{}-{}-{host}", self.client.project(), self.locket.name)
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

    /// Deletes the image `name`, which is deleted already where it is absent.
    async fn delete_image(&self, name: &str) -> Result<()> {
        let url = self.client.compute(&format!("global/images/{name}"));
        self.client.delete(&url).await
    }

    /// Returns the name of the image `machine` boots, imported through the bucket `staging`
    /// where the locket keeps it not ready or not at all, and once imported each other image the
    /// locket keeps of its architecture deleted ([`machine::superseded`]).
    async fn boot(&self, machine: &Machine, staging: &str) -> Result<String> {
        let images = self.images()?;
        let name = machine::image(
            &self.locket.name,
            &image::hash(&images, &machine.image).await?,
        );
        let architecture = machine::architecture(machine.platform)?;
        let held = self.client.images().await?;
        let kept = held
            .iter()
            .find(|image| image.name == name && machine::kept(image, &self.locket));
        match kept {
            Some(image) if image.status.as_deref() == Some(READY) => return Ok(name),
            Some(_) => self.delete_image(&name).await?,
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
            json!({ LOCKET: self.locket.label() }),
            Some(architecture),
        )
        .await?;
        for image in machine::superseded(&held, &self.locket, &name, architecture) {
            self.delete_image(image).await?;
        }
        Ok(name)
    }

    /// Returns the URL of the external address of `host` in `zone`'s region.
    fn address(&self, zone: &Zone, host: &str) -> String {
        self.client.compute(&format!(
            "regions/{}/addresses/{}",
            zone.region(),
            machine::instance(&self.locket.name, host)
        ))
    }

    /// Returns the external address of `host` in `zone`'s region, where the locket reserved it.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the project holds an address of its name the locket did not
    /// reserve.
    async fn held_address(&self, zone: &Zone, host: &str) -> Result<Option<wire::Address>> {
        let address: Option<wire::Address> = self.client.find(&self.address(zone, host)).await?;
        match address {
            Some(address) if !machine::reserved(&address, &self.locket) => Err(Error::Reject(
                format!("address `{}` was not reserved by this locket", address.name),
            )),
            address => Ok(address),
        }
    }

    /// Returns the IP address of `host`'s external address in `zone`'s region, reserved where
    /// the project holds none.
    async fn reserve(&self, zone: &Zone, host: &str) -> Result<String> {
        if self.held_address(zone, host).await?.is_none() {
            let addresses = self
                .client
                .compute(&format!("regions/{}/addresses", zone.region()));
            let body = machine::reservation(&self.locket, host);
            self.client
                .operate(Method::POST, &addresses, Some(&body))
                .await?;
        }
        let address = self
            .held_address(zone, host)
            .await?
            .and_then(|held| held.address);
        address.ok_or_else(|| {
            Error::Retry(format!(
                "address `{}` holds no IP address yet",
                machine::instance(&self.locket.name, host)
            ))
        })
    }

    /// Makes the instance of `machine`, whose settings are `settings`, through the bucket
    /// `staging`.
    async fn insert(&self, machine: &Machine, settings: &Settings, staging: &str) -> Result<()> {
        let zone = &settings.zone;
        let address = self.reserve(zone, &machine.host).await?;
        let bucket = json!({
            "name": staging,
            "location": zone.region(),
            "labels": { LOCKET: self.locket.label(), HOST: machine.host },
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
        let volume = machine::volume(&self.locket.name, &machine.host);
        let disk = provider::disk::volume(&machine.credential).map_err(archiving)?;
        let mut staged = self.stage(staging, VOLUME, disk.len() as u64).await?;
        staged.write(&disk).await?;
        staged.finish().await?;
        let labels = json!({ LOCKET: self.locket.label(), HOST: machine.host });
        self.import(&volume, staging, VOLUME, labels, None).await?;
        let project = self.client.project();
        let instance = machine::insert(
            machine,
            settings,
            &self.locket,
            project,
            &boot,
            &volume,
            &address,
        );
        let instances = self.client.compute(&format!("zones/{zone}/instances"));
        self.client
            .operate(Method::POST, &instances, Some(&instance))
            .await?;
        self.open(machine).await
    }

    /// Returns the URL of the firewall rule of `host`.
    fn firewall(&self, host: &str) -> String {
        self.client.compute(&format!(
            "global/firewalls/{}",
            machine::instance(&self.locket.name, host)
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
            Some(rule) if !machine::owned(&rule, &self.locket) => Err(Error::Reject(format!(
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

    /// Returns `host`'s snapshot schedule at `url`, where the locket made it.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the project holds a resource policy of its name the locket did not
    /// make.
    async fn policy(&self, url: &str) -> Result<Option<wire::ResourcePolicy>> {
        let policy: Option<wire::ResourcePolicy> = self.client.find(url).await?;
        match policy {
            Some(policy) if !machine::scheduled(&policy, &self.locket) => {
                Err(Error::Reject(format!(
                    "snapshot schedule `{}` was not made by this locket",
                    policy.name
                )))
            }
            policy => Ok(policy),
        }
    }

    /// Holds the snapshot schedule of `host`, whose instance is made, to `settings`: makes it or
    /// changes it in place and attaches it to the boot disk where `settings` state one, and
    /// detaches and deletes it where they state none.
    async fn schedule(&self, host: &str, settings: &Settings) -> Result<()> {
        let zone = &settings.zone;
        let path = machine::policy(&self.locket.name, host, zone);
        let url = self.client.compute(&path);
        let held = self.policy(&url).await?;
        let name = machine::instance(&self.locket.name, host);
        let disk = self.client.compute(&format!("zones/{zone}/disks/{name}"));
        let found: wire::Disk = self.client.call(Method::GET, &disk, None).await?;
        let attached = held
            .as_ref()
            .is_some_and(|policy| machine::attached(&found, policy));
        let policies = json!({ "resourcePolicies": [path] });
        match (settings.snapshots, held) {
            (None, None) => return Ok(()),
            (None, Some(_)) => {
                if attached {
                    let detach = format!("{disk}/removeResourcePolicies");
                    self.client
                        .operate(Method::POST, &detach, Some(&policies))
                        .await?;
                }
                return self.client.delete(&url).await;
            }
            (Some(schedule), None) => {
                let made = machine::schedule(&self.locket, host, schedule);
                let regional = format!("regions/{}/resourcePolicies", zone.region());
                self.client
                    .operate(Method::POST, &self.client.compute(&regional), Some(&made))
                    .await?;
            }
            (Some(schedule), Some(held)) => {
                if machine::held_schedule(&held) != Some(schedule) {
                    let changed = machine::reschedule(schedule);
                    self.client
                        .operate(Method::PATCH, &url, Some(&changed))
                        .await?;
                }
            }
        }
        if !attached {
            let attach = format!("{disk}/addResourcePolicies");
            self.client
                .operate(Method::POST, &attach, Some(&policies))
                .await?;
        }
        Ok(())
    }

    /// Deletes the snapshot schedule of `host` in `zone`'s region, where the locket made it.
    async fn unschedule(&self, zone: &Zone, host: &str) -> Result<()> {
        let url = self
            .client
            .compute(&machine::policy(&self.locket.name, host, zone));
        if self.policy(&url).await?.is_some() {
            self.client.delete(&url).await?;
        }
        Ok(())
    }

    /// Deletes what making `host`'s instance staged: its credential's image, and its staging
    /// bucket with what it holds.
    async fn unstage(&self, host: &str) -> Result<()> {
        self.delete_image(&machine::volume(&self.locket.name, host))
            .await?;
        let staging = self.staging(host);
        for object in [BOOT, VOLUME] {
            self.client
                .remove(&format!("{STORAGE}b/{staging}/o/{object}"))
                .await?;
        }
        self.client.remove(&format!("{STORAGE}b/{staging}")).await
    }

    /// Returns the locket's network, where the locket made it.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the project holds a network of its name the locket did not make.
    async fn network(&self) -> Result<Option<wire::Network>> {
        let url = self.client.compute(&machine::network(&self.locket.name));
        let network: Option<wire::Network> = self.client.find(&url).await?;
        match network {
            Some(network) if !machine::networked(&network, &self.locket) => Err(Error::Reject(
                format!("network `{}` was not made by this locket", network.name),
            )),
            network => Ok(network),
        }
    }

    /// Makes the locket's network, where the project holds none.
    async fn make_network(&self) -> Result<()> {
        if self.network().await?.is_none() {
            let body = machine::auto_network(&self.locket);
            let networks = self.client.compute("global/networks");
            self.client
                .operate(Method::POST, &networks, Some(&body))
                .await?;
        }
        Ok(())
    }

    /// Deletes the locket's network, where the locket made it, and the boot images the locket
    /// keeps ([`machine::kept`]), where the project holds no instance of the locket's.
    async fn remove_network(&self) -> Result<()> {
        let instances = self.client.instances().await?;
        let held = instances
            .iter()
            .any(|instance| machine::ours(instance, &self.locket));
        if held {
            return Ok(());
        }
        if self.network().await?.is_some() {
            let url = self.client.compute(&machine::network(&self.locket.name));
            self.client.delete(&url).await?;
        }
        let images = self.client.images().await?;
        let kept = images
            .iter()
            .filter(|image| machine::kept(image, &self.locket));
        for image in kept {
            self.delete_image(&image.name).await?;
        }
        Ok(())
    }

    /// Makes `machine`: the locket's network where the project holds none, its instance, then its
    /// snapshot schedule. Returns it as the project holds it.
    async fn make(&self, machine: Machine) -> Result<Machine> {
        let settings = machine::stated(&machine)?;
        self.make_network().await?;
        self.unstage(&machine.host).await?;
        let staging = self.staging(&machine.host);
        let made = self.insert(&machine, &settings, &staging).await;
        let unstaged = self.unstage(&machine.host).await;
        made?;
        unstaged?;
        self.schedule(&machine.host, &settings).await?;
        self.machine(&machine.host).await
    }

    /// Changes the machine `from` to `to`: its machine type, with the instance stopped, the
    /// size of its boot disk, which only grows, its snapshot schedule, and its ports.
    async fn change(&self, from: Machine, to: Machine) -> Result<Machine> {
        let held = machine::settings(&from)?;
        let settings = machine::stated(&to)?;
        let (zone, host) = (&settings.zone, &to.host);
        let name = machine::instance(&self.locket.name, host);
        let grown = match (held.disk, settings.disk) {
            (Some(held), Some(stated)) if stated < held => {
                return Err(Error::Reject(format!(
                    "the disk of machine `{host}` is {held}, and a disk does not shrink"
                )));
            }
            (held, Some(_)) if held != settings.disk => settings.disk_gib(),
            _ => None,
        };
        let instance = self
            .client
            .compute(&format!("zones/{zone}/instances/{name}"));
        if held.machine_type != settings.machine_type {
            let machine_type = &settings.machine_type;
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
        if held.snapshots != settings.snapshots {
            self.schedule(host, &settings).await?;
        }
        self.open(&to).await?;
        self.machine(host).await
    }

    /// Deletes the instance of `machine`, then its snapshot schedule, where the locket made
    /// them.
    async fn remove(&self, machine: &Machine) -> Result<()> {
        let zone = machine::settings(machine)?.zone;
        let name = machine::instance(&self.locket.name, &machine.host);
        let url = self
            .client
            .compute(&format!("zones/{zone}/instances/{name}"));
        if let Some(instance) = self.client.find::<wire::Instance>(&url).await? {
            if !machine::ours(&instance, &self.locket) {
                return Err(Error::Reject(format!(
                    "instance `{name}` was not made by this locket"
                )));
            }
            self.client.delete(&url).await?;
        }
        self.unschedule(&zone, &machine.host).await
    }

    /// Releases the external address of `host` in `zone`'s region, where the locket reserved it.
    async fn release(&self, zone: &Zone, host: &str) -> Result<()> {
        if self.held_address(zone, host).await?.is_some() {
            self.client.delete(&self.address(zone, host)).await?;
        }
        Ok(())
    }

    /// Replaces the machine `from` with `to`: deletes its instance and its snapshot schedule,
    /// releases its address where `to` is in another region, then makes `to`, which takes the
    /// address its region holds.
    async fn replace(&self, from: Machine, to: Machine) -> Result<Machine> {
        let held = machine::settings(&from)?.zone;
        let moved = held.region() != machine::stated(&to)?.zone.region();
        self.remove(&from).await?;
        if moved {
            self.release(&held, &from.host).await?;
        }
        self.make(to).await
    }

    /// Returns what the project holds that makes the locket's machines.
    async fn listed(&self) -> Result<machine::Listed> {
        Ok(machine::Listed {
            instances: self.client.instances().await?,
            firewalls: self.client.firewalls().await?,
            addresses: self.client.addresses().await?,
            disks: self.client.disks().await?,
            policies: self.client.policies().await?,
            networks: self.client.networks().await?,
        })
    }

    /// Returns the machine of `host`, as the project holds it.
    ///
    /// # Errors
    ///
    /// [`Error::Retry`] where the project lists none yet.
    async fn machine(&self, host: &str) -> Result<Machine> {
        let held = machine::machines(&self.listed().await?, &self.locket);
        let held = held.into_iter().find(|machine| machine.host == host);
        held.ok_or_else(|| Error::Retry(format!("the project lists no machine `{host}` yet")))
    }

    /// Returns each machine the locket made, with the addresses the project assigned it.
    ///
    /// # Errors
    ///
    /// [`Error::Retry`] where the project cannot answer now, and [`Error::Reject`] where it
    /// refuses the read.
    pub(crate) async fn machines(&self) -> Result<Vec<machines::Held>> {
        Ok(machine::addressed(&self.listed().await?, &self.locket))
    }

    /// Deletes `machine`: its instance and its snapshot schedule, its firewall rule and its
    /// address, then the locket's network and its images where it was the locket's last.
    async fn delete(&self, machine: &Machine) -> Result<()> {
        let zone = machine::settings(machine)?.zone;
        self.remove(machine).await?;
        if self.rule(&machine.host).await?.is_some() {
            self.client.delete(&self.firewall(&machine.host)).await?;
        }
        self.release(&zone, &machine.host).await?;
        self.remove_network().await
    }

    /// Returns the bucket `name`, where the locket made it.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] where the project holds a bucket of its name the locket did not make.
    async fn bucket(&self, name: &str) -> Result<Option<wire::Bucket>> {
        let url = format!("{STORAGE}b/{name}");
        match self.client.find::<wire::Bucket>(&url).await? {
            Some(found) if !bucket::held(&found, &self.locket).owned => Err(Error::Reject(
                format!("bucket `{name}` was not made by this locket"),
            )),
            found => Ok(found),
        }
    }
}

/// The project's machines: each a Compute Engine instance with its network, its address, its
/// firewall rule and its snapshot schedule.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Instances;

impl Kind for Instances {
    type Account = Project;
    type Resource = Machine;

    fn resource(machine: &Machine) -> Resource {
        machine::resource(machine)
    }

    fn as_stated(held: &Machine, stated: &Machine) -> Machine {
        machine::as_stated(held, stated)
    }

    fn replaces(from: &Machine, to: &Machine) -> bool {
        machine::replaced(from, to)
    }

    async fn list(project: &Project, stated: &[Machine]) -> Result<Vec<Held<Machine>>> {
        let listed = project.listed().await?;
        machine::check(stated, &listed, &project.locket)?;
        let held = machine::machines(&listed, &project.locket);
        Ok(held.into_iter().map(Held::owned).collect())
    }

    async fn create(project: &Project, machine: &Machine) -> Result<Machine> {
        project.make(machine.clone()).await
    }

    async fn update(project: &Project, from: &Machine, to: &Machine) -> Result<Machine> {
        project.change(from.clone(), to.clone()).await
    }

    async fn replace(project: &Project, from: &Machine, to: &Machine) -> Result<Machine> {
        project.replace(from.clone(), to.clone()).await
    }

    async fn delete(project: &Project, machine: &Machine) -> Result<()> {
        project.delete(machine).await
    }
}

/// The project's buckets of hosts' services: each a Cloud Storage bucket.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Buckets;

impl Kind for Buckets {
    type Account = Project;
    type Resource = Stored;

    fn resource(stored: &Stored) -> Resource {
        bucket::resource(stored)
    }

    async fn list(project: &Project, _: &[Stored]) -> Result<Vec<Held<Stored>>> {
        let buckets = project.client.buckets().await?;
        let held = buckets
            .iter()
            .map(|held| bucket::held(held, &project.locket));
        Ok(held.collect())
    }

    async fn create(project: &Project, stored: &Stored) -> Result<Stored> {
        let url = format!("{STORAGE}b?project={}", project.client.project());
        let body = bucket::insert(stored, &project.locket);
        let made: wire::Bucket = project.client.call(Method::POST, &url, Some(&body)).await?;
        Ok(bucket::held(&made, &project.locket).thing)
    }

    async fn update(project: &Project, from: &Stored, to: &Stored) -> Result<Stored> {
        if from.location != to.location {
            return Err(Error::Reject(format!(
                "bucket `{}` keeps the location it was made in",
                to.name
            )));
        }
        project
            .bucket(&to.name)
            .await?
            .ok_or_else(|| Error::Reject(format!("no bucket `{}`", to.name)))?;
        let url = format!("{STORAGE}b/{}", to.name);
        let class = json!({ "storageClass": to.class });
        let made: wire::Bucket = project
            .client
            .call(Method::PATCH, &url, Some(&class))
            .await?;
        Ok(bucket::held(&made, &project.locket).thing)
    }

    async fn delete(project: &Project, stored: &Stored) -> Result<()> {
        if project.bucket(&stored.name).await?.is_some() {
            let url = format!("{STORAGE}b/{}", stored.name);
            project.client.remove(&url).await?;
        }
        Ok(())
    }
}
