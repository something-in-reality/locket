//! The Google Cloud project, as one request reaches it: its machines and its buckets.
//!
//! A machine is held to what is stated in three parts: [`Project::listed`] reads what the project
//! holds, [`machine::steps`] decides the steps that make it hold the machine, and
//! [`Project::take`] sends each step.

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
use crate::machine::{HOST, LOCKET, Locket, Step};
use crate::wire::Key;
use crate::{bucket, machine, wire};

/// The size of an upload's chunk.
const CHUNK: usize = 32 * Upload::QUANTUM;

/// The object of a staging bucket that holds the archive of a boot image.
const BOOT: &str = "disk.tar.gz";

/// The object of a staging bucket that holds the archive of a credential's volume.
const VOLUME: &str = "volume.tar.gz";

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

    /// Returns what the project holds that makes the locket's machines.
    async fn listed(&self) -> Result<machine::Listed> {
        Ok(machine::Listed {
            project: self.client.project().to_owned(),
            instances: self.client.instances().await?,
            firewalls: self.client.firewalls().await?,
            addresses: self.client.addresses().await?,
            disks: self.client.disks().await?,
            policies: self.client.policies().await?,
            networks: self.client.networks().await?,
            images: self.client.images().await?,
            buckets: self.client.buckets().await?,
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

    /// Makes the machine of `host` what `stated` states, or deletes it where `stated` is `None`:
    /// lists the project, names the boot image where an instance is made ([`machine::makes`]),
    /// and takes each of [`machine::steps`] in order.
    async fn converge(&self, host: &str, stated: Option<&Machine>) -> Result<()> {
        let listed = self.listed().await?;
        let made = stated.filter(|stated| machine::makes(stated, &listed, &self.locket));
        let boot = match made {
            Some(made) => {
                let hash = image::hash(&self.images()?, &made.image).await?;
                Some(machine::image(&self.locket.name, &hash))
            }
            None => None,
        };
        let steps = machine::steps(host, stated, &listed, boot.as_deref(), &self.locket)?;
        for step in &steps {
            self.take(step, stated).await?;
        }
        Ok(())
    }

    /// Makes `machine` what it states, and returns it as the project then holds it.
    async fn hold(&self, machine: &Machine) -> Result<Machine> {
        self.converge(&machine.host, Some(machine)).await?;
        self.machine(&machine.host).await
    }

    /// Sends `step`, a step toward what `machine` states, or toward its deletion where it is
    /// `None`.
    ///
    /// # Panics
    ///
    /// Panics where `step` uploads or makes an instance and `machine` is `None`, which
    /// [`machine::steps`] never yields.
    pub(crate) async fn take(&self, step: &Step, machine: Option<&Machine>) -> Result<()> {
        let stated = || machine.expect("steps upload and make an instance of a stated machine");
        let client = &self.client;
        let compute = |path: &str| client.compute(path);
        match step {
            Step::MakeNetwork(body) => {
                let networks = compute("global/networks");
                client.operate(Method::POST, &networks, Some(body)).await
            }
            Step::Reserve { region, body } => {
                let addresses = compute(&format!("regions/{region}/addresses"));
                client.operate(Method::POST, &addresses, Some(body)).await
            }
            Step::Release { region, name } => {
                let address = compute(&format!("regions/{region}/addresses/{name}"));
                client.delete(&address).await
            }
            Step::MakeBucket(body) => {
                let buckets = format!("{STORAGE}b?project={}", client.project());
                let _: IgnoredAny = client.call(Method::POST, &buckets, Some(body)).await?;
                Ok(())
            }
            Step::ImportBoot {
                name,
                bucket,
                architecture,
                superseded,
            } => {
                let mut disk: Image<File> = image::open(&self.images()?, &stated().image).await?;
                let mut staged = self.stage(bucket, BOOT, disk.size()).await?;
                while let Some(bytes) = disk.next().await? {
                    staged.write(bytes).await?;
                }
                staged.finish().await?;
                let labels = json!({ LOCKET: self.locket.label() });
                self.import(name, bucket, BOOT, labels, Some(architecture))
                    .await?;
                for image in superseded {
                    self.delete_image(image).await?;
                }
                Ok(())
            }
            Step::ImportVolume { name, bucket } => {
                let machine = stated();
                let disk = provider::disk::volume(&machine.credential).map_err(archiving)?;
                let mut staged = self.stage(bucket, VOLUME, disk.len() as u64).await?;
                staged.write(&disk).await?;
                staged.finish().await?;
                let labels = json!({ LOCKET: self.locket.label(), HOST: machine.host });
                self.import(name, bucket, VOLUME, labels, None).await
            }
            Step::Insert {
                name,
                settings,
                boot,
                volume,
            } => {
                let zone = &settings.zone;
                let url = compute(&format!("regions/{}/addresses/{name}", zone.region()));
                let address: Option<wire::Address> = client.find(&url).await?;
                let address = address.and_then(|held| held.address).ok_or_else(|| {
                    Error::Retry(format!("address `{name}` holds no IP address yet"))
                })?;
                let instance = machine::insert(
                    stated(),
                    settings,
                    &self.locket,
                    client.project(),
                    boot,
                    volume,
                    &address,
                );
                let instances = compute(&format!("zones/{zone}/instances"));
                client
                    .operate(Method::POST, &instances, Some(&instance))
                    .await
            }
            Step::Stop { zone, name } => {
                let stop = compute(&format!("zones/{zone}/instances/{name}/stop"));
                client.operate(Method::POST, &stop, None).await
            }
            Step::SetMachineType {
                zone,
                name,
                machine_type,
            } => {
                let set = compute(&format!("zones/{zone}/instances/{name}/setMachineType"));
                let machine_type = format!("zones/{zone}/machineTypes/{machine_type}");
                let body = json!({ "machineType": machine_type });
                client.operate(Method::POST, &set, Some(&body)).await
            }
            Step::Start { zone, name } => {
                let start = compute(&format!("zones/{zone}/instances/{name}/start"));
                client.operate(Method::POST, &start, None).await
            }
            Step::DeleteInstance { zone, name } => {
                let instance = compute(&format!("zones/{zone}/instances/{name}"));
                client.delete(&instance).await
            }
            Step::Resize { zone, name, gib } => {
                let resize = compute(&format!("zones/{zone}/disks/{name}/resize"));
                let size = json!({ "sizeGb": gib.to_string() });
                client.operate(Method::POST, &resize, Some(&size)).await
            }
            Step::MakeRule(body) => {
                let firewalls = compute("global/firewalls");
                client.operate(Method::POST, &firewalls, Some(body)).await
            }
            Step::ChangeRule { name, body } => {
                let rule = compute(&format!("global/firewalls/{name}"));
                client.operate(Method::PATCH, &rule, Some(body)).await
            }
            Step::DeleteRule(name) => {
                let rule = compute(&format!("global/firewalls/{name}"));
                client.delete(&rule).await
            }
            Step::MakeSchedule { region, body } => {
                let policies = compute(&format!("regions/{region}/resourcePolicies"));
                client.operate(Method::POST, &policies, Some(body)).await
            }
            Step::ChangeSchedule { policy, body } => {
                let policy = compute(policy);
                client.operate(Method::PATCH, &policy, Some(body)).await
            }
            Step::Attach { zone, disk, policy } => {
                let attach = compute(&format!("zones/{zone}/disks/{disk}/addResourcePolicies"));
                let policies = json!({ "resourcePolicies": [policy] });
                client.operate(Method::POST, &attach, Some(&policies)).await
            }
            Step::Detach { zone, disk, policy } => {
                let detach = compute(&format!(
                    "zones/{zone}/disks/{disk}/removeResourcePolicies"
                ));
                let policies = json!({ "resourcePolicies": [policy] });
                client.operate(Method::POST, &detach, Some(&policies)).await
            }
            Step::DeleteSchedule(policy) => client.delete(&compute(policy)).await,
            Step::Unstage { bucket } => {
                for object in [BOOT, VOLUME] {
                    let object = format!("{STORAGE}b/{bucket}/o/{object}");
                    client.remove(&object).await?;
                }
                client.remove(&format!("{STORAGE}b/{bucket}")).await
            }
            Step::DeleteImage(name) => self.delete_image(name).await,
            Step::DeleteNetwork(name) => client.delete(&compute(&machine::network(name))).await,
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
        project.hold(machine).await
    }

    async fn update(project: &Project, _: &Machine, to: &Machine) -> Result<Machine> {
        project.hold(to).await
    }

    async fn replace(project: &Project, _: &Machine, to: &Machine) -> Result<Machine> {
        project.hold(to).await
    }

    async fn delete(project: &Project, machine: &Machine) -> Result<()> {
        project.converge(&machine.host, None).await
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
        let change = bucket::change(from, to)?;
        let url = format!("{STORAGE}b/{}", to.name);
        let made: wire::Bucket = project
            .client
            .call(Method::PATCH, &url, Some(&change))
            .await?;
        Ok(bucket::held(&made, &project.locket).thing)
    }

    async fn delete(project: &Project, stored: &Stored) -> Result<()> {
        let url = format!("{STORAGE}b/{}", stored.name);
        project.client.remove(&url).await
    }
}
