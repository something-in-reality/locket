//! The Google Cloud project, as accessed by one request: its machines and its buckets.
//!
//! A machine is created or changed in three parts: [`Project::listed`] reads the project's
//! resources, [`machine::steps`] computes the steps that create or change the machine, and
//! [`Project::take`] performs each step.

use http::Method;
use infrastructure::disk::Stamp;
use infrastructure::image::Image;
use infrastructure::{Held, Kind};
use locket::schema;
use locket::schema::provider::Resource;
use locket::schema::provider::machine as machines;
use serde::de::IgnoredAny;
use serde_json::json;

use crate::Provision;
use crate::archive::Archive;
use crate::bucket::Stored;
use crate::client::{Client, STORAGE, Upload};
use crate::error::{Error, Result};
use crate::machine::{LOCKET, Locket, Machine, Step};
use crate::wire::Key;
use crate::{bucket, machine, wire};

/// The size of an upload's chunk.
const CHUNK: usize = 32 * Upload::QUANTUM;

/// The object in a staging bucket that contains the archive of a boot image.
const BOOT: &str = "disk.tar.gz";

/// The project, for one request: its client and the locket.
#[derive(Debug)]
pub(crate) struct Project {
    client: Client,
    locket: Locket,
}

/// An archive being uploaded as it is written.
#[derive(Debug)]
struct Staged {
    upload: Upload,
    archive: Archive,
    /// The disk's bytes written.
    written: u64,
}

impl Staged {
    /// Writes the disk's next `bytes`, and uploads each complete chunk of the archive.
    async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.archive.write(bytes).map_err(Error::Archive)?;
        self.written += bytes.len() as u64;
        while self.archive.pending() > CHUNK {
            self.upload.put(self.archive.take(CHUNK), false).await?;
        }
        Ok(())
    }

    /// Writes the disk's bytes `bytes` at `at`, after zeros from the end of those written.
    async fn write_at(&mut self, at: u64, bytes: &[u8]) -> Result<()> {
        static ZEROS: [u8; 1 << 16] = [0; 1 << 16];
        while self.written < at {
            let length = (at - self.written).min(ZEROS.len() as u64) as usize;
            self.write(&ZEROS[..length]).await?;
        }
        self.write(bytes).await
    }

    /// Ends the archive, and uploads its rest.
    async fn finish(mut self) -> Result<()> {
        let rest = self.archive.finish().map_err(Error::Archive)?;
        self.upload.put(rest, true).await
    }
}

impl Project {
    /// Returns the client of the project's APIs.
    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    /// Returns the locket for which the project's resources are created.
    pub(crate) fn locket(&self) -> &Locket {
        &self.locket
    }

    /// Returns the project's number, which workload identity's IAM uses to name the project.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Project`] if Resource Manager has no project with the client's id.
    pub(crate) async fn number(&self) -> Result<String> {
        let url = format!(
            "https://cloudresourcemanager.googleapis.com/v3/projects/{}",
            self.client.project()
        );
        let found: Option<serde_json::Value> = self.client.find(&url).await?;
        let name = found.as_ref().and_then(|found| found["name"].as_str());
        let number = name.and_then(|name| name.strip_prefix("projects/"));
        number.map(str::to_owned).ok_or_else(|| Error::Project {
            project: self.client.project().to_owned(),
        })
    }

    /// Creates the project `project` for `locket`, accessed as the service account of `key`.
    pub(crate) fn new(project: String, key: Key, locket: Locket) -> Project {
        Project {
            client: Client::new(project, key),
            locket,
        }
    }

    /// Begins uploading the archive of a disk of `size` bytes as `object` in the bucket `bucket`.
    async fn stage(&self, bucket: &str, object: &str, size: u64) -> Result<Staged> {
        let archive = Archive::new(size).map_err(Error::Archive)?;
        let upload = self
            .client
            .upload(bucket, object, crate::archive::MEDIA_TYPE)
            .await?;
        Ok(Staged {
            upload,
            archive,
            written: 0,
        })
    }

    /// Imports the archive `object` in the bucket `bucket` as the image `name`, labelled
    /// `labels`. If `architecture` is given, the image is bootable on that architecture.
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

    /// Deletes the image `name`. Succeeds if it does not exist.
    async fn delete_image(&self, name: &str) -> Result<()> {
        let url = self.client.compute(&format!("global/images/{name}"));
        self.client.delete(&url).await
    }

    /// Returns the project's resources that make up the locket's machines.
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

    /// Returns the machine of `host` as it exists in the project.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unlisted`] if the project does not list the machine yet.
    async fn machine(&self, host: &str) -> Result<Machine> {
        let held = machine::machines(&self.listed().await?, &self.locket);
        let held = held.into_iter().find(|machine| machine.host == host);
        held.ok_or_else(|| Error::Unlisted {
            host: host.to_owned(),
        })
    }

    /// Returns each machine the locket created, with the addresses the project assigned to it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] if the project cannot be read.
    pub(crate) async fn machines(&self) -> Result<Vec<machines::Held>> {
        Ok(machine::addressed(&self.listed().await?, &self.locket))
    }

    /// Creates or changes the machine of `host` to match `stated`, using `provision` if its
    /// instance is created, or deletes the machine if `stated` is `None`. Performs each of
    /// [`machine::steps`] from `listed`, the project's resources as the plan read them, in order.
    async fn converge(
        &self,
        listed: &machine::Listed,
        host: &str,
        stated: Option<&Machine>,
        mut provision: Option<Provision>,
    ) -> Result<()> {
        for step in &machine::steps(host, stated, listed, &self.locket)? {
            self.take(step, stated, &mut provision).await?;
        }
        Ok(())
    }

    /// Brings `machine` to its declared state from `listed`, using `provision` if its instance is
    /// created, and returns the machine as it then exists in the project.
    async fn hold(
        &self,
        listed: &machine::Listed,
        machine: &Machine,
        provision: Option<Provision>,
    ) -> Result<Machine> {
        self.converge(listed, &machine.host, Some(machine), provision)
            .await?;
        self.machine(&machine.host).await
    }

    /// Performs `step`, a step toward the state declared by `machine`, or toward the machine's
    /// deletion if `machine` is `None`. Only [`Step::ImportBoot`] reads `provision`, and it takes
    /// it: the boot image is its image, with its credential written on the ESP.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Replan`] if the step imports a boot image and `provision` is `None`. In
    /// that case the change was planned without creating an instance, and a new plan creates it.
    ///
    /// # Panics
    ///
    /// Panics if `step` uploads or creates an instance and `machine` is `None`. [`machine::steps`]
    /// never yields such a step.
    pub(crate) async fn take(
        &self,
        step: &Step,
        machine: Option<&Machine>,
        provision: &mut Option<Provision>,
    ) -> Result<()> {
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
            } => {
                let Provision { image, credential } =
                    provision.take().ok_or_else(|| Error::Replan {
                        image: name.clone(),
                    })?;
                let unread = |source| Error::Image {
                    image: name.clone(),
                    source,
                };
                let mut disk = Image::new(image).await.map_err(unread)?;
                let mut staged = self.stage(bucket, BOOT, disk.size()).await?;
                let mut stamp = Stamp::new(&credential);
                while let Some(bytes) = disk.next().await.map_err(unread)? {
                    for (at, run) in stamp.take(bytes).map_err(Error::Archive)? {
                        staged.write_at(at, &run).await?;
                    }
                }
                stamp.finish().map_err(Error::Archive)?;
                staged.write_at(disk.size(), &[]).await?;
                staged.finish().await?;
                let labels = json!({ LOCKET: self.locket.label() });
                self.import(name, bucket, BOOT, labels, Some(architecture))
                    .await
            }
            Step::Insert {
                name,
                settings,
                boot,
            } => {
                let zone = &settings.zone;
                let url = compute(&format!("regions/{}/addresses/{name}", zone.region()));
                let address: Option<wire::Address> = client.find(&url).await?;
                let address =
                    address
                        .and_then(|held| held.address)
                        .ok_or_else(|| Error::Unaddressed {
                            address: name.clone(),
                        })?;
                let instance = machine::insert(
                    stated(),
                    settings,
                    &self.locket,
                    client.project(),
                    boot,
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
                let detach = compute(&format!("zones/{zone}/disks/{disk}/removeResourcePolicies"));
                let policies = json!({ "resourcePolicies": [policy] });
                client.operate(Method::POST, &detach, Some(&policies)).await
            }
            Step::DeleteSchedule(policy) => client.delete(&compute(policy)).await,
            Step::Unstage { bucket } => {
                let object = format!("{STORAGE}b/{bucket}/o/{BOOT}");
                client.remove(&object).await?;
                client.remove(&format!("{STORAGE}b/{bucket}")).await
            }
            Step::DeleteImage(name) => self.delete_image(name).await,
            Step::DeleteNetwork(name) => client.delete(&compute(&machine::network(name))).await,
        }
    }
}

/// The project's machines. Each is a Compute Engine instance with its network, address, firewall
/// rule and snapshot schedule.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Instances;

impl Kind for Instances {
    type Account = Project;
    type Resource = Machine;
    type Content = Option<Provision>;
    type Listed = machine::Listed;

    fn resource(machine: &Machine) -> Resource {
        machine::resource(machine)
    }

    fn as_stated(held: &Machine, stated: &Machine) -> Machine {
        machine::as_stated(held, stated)
    }

    fn replaces(from: &Machine, to: &Machine) -> bool {
        machine::replaced(from, to)
    }

    async fn list(
        project: &Project,
        stated: &[Machine],
    ) -> schema::Result<(Vec<Held<Machine>>, machine::Listed)> {
        let listed = project.listed().await?;
        machine::check(stated, &listed, &project.locket)?;
        let held = machine::machines(&listed, &project.locket);
        Ok((held.into_iter().map(Held::owned).collect(), listed))
    }

    async fn create(
        project: &Project,
        listed: &machine::Listed,
        machine: &Machine,
        provision: Option<Provision>,
    ) -> schema::Result<Machine> {
        let provision = machine::provided(machine, provision)?;
        Ok(project.hold(listed, machine, Some(provision)).await?)
    }

    async fn update(
        project: &Project,
        listed: &machine::Listed,
        _: &Machine,
        to: &Machine,
    ) -> schema::Result<Machine> {
        Ok(project.hold(listed, to, None).await?)
    }

    async fn replace(
        project: &Project,
        listed: &machine::Listed,
        _: &Machine,
        to: &Machine,
        provision: Option<Provision>,
    ) -> schema::Result<Machine> {
        let provision = machine::provided(to, provision)?;
        Ok(project.hold(listed, to, Some(provision)).await?)
    }

    async fn delete(
        project: &Project,
        listed: &machine::Listed,
        machine: &Machine,
    ) -> schema::Result<()> {
        Ok(project.converge(listed, &machine.host, None, None).await?)
    }
}

/// The project's buckets for hosts' services. Each is a Cloud Storage bucket.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Buckets;

impl Kind for Buckets {
    type Account = Project;
    type Resource = Stored;
    type Content = ();
    type Listed = ();

    fn resource(stored: &Stored) -> Resource {
        bucket::resource(stored)
    }

    async fn list(project: &Project, _: &[Stored]) -> schema::Result<(Vec<Held<Stored>>, ())> {
        let buckets = project.client.buckets().await?;
        let held = buckets
            .iter()
            .map(|held| bucket::held(held, &project.locket));
        Ok((held.collect(), ()))
    }

    async fn create(project: &Project, (): &(), stored: &Stored, (): ()) -> schema::Result<Stored> {
        let url = format!("{STORAGE}b?project={}", project.client.project());
        let body = bucket::insert(stored, &project.locket);
        let made: wire::Bucket = project.client.call(Method::POST, &url, Some(&body)).await?;
        Ok(bucket::held(&made, &project.locket).thing)
    }

    async fn update(
        project: &Project,
        (): &(),
        from: &Stored,
        to: &Stored,
    ) -> schema::Result<Stored> {
        let change = bucket::change(from, to)?;
        let url = format!("{STORAGE}b/{}", to.name);
        let made: wire::Bucket = project
            .client
            .call(Method::PATCH, &url, Some(&change))
            .await?;
        Ok(bucket::held(&made, &project.locket).thing)
    }

    async fn delete(project: &Project, (): &(), stored: &Stored) -> schema::Result<()> {
        let url = format!("{STORAGE}b/{}", stored.name);
        Ok(project.client.remove(&url).await?)
    }
}
