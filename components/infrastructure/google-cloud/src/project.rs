//! The Google Cloud project, as accessed by one request: its machines and its buckets.
//!
//! A machine is created or changed in three parts: [`Project::listed`] reads the project's
//! resources, [`machine::steps`] computes the steps that create or change the machine, and
//! [`Project::take`] performs each step.

use std::collections::BTreeSet;

use http::Method;
use infrastructure::{Found, Kind};
use locket::schema;
use locket::schema::provider::Resource;
use locket::schema::provider::machine as machines;
use serde::de::IgnoredAny;
use serde_json::json;

use crate::Provision;
use crate::archive::Archive;
use crate::bucket::Stored;
use crate::client::{Client, STORAGE, Upload};
use crate::disk::Stamp;
use crate::error::{Error, Result};
use crate::image::Image;
use crate::machine::{Compared, LOCKET, Locket, Machine, Step};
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

    /// Returns each machine the locket created, with the addresses the project assigned to it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] if the project cannot be read.
    pub(crate) async fn machines(&self) -> Result<Vec<machines::Existing>> {
        Ok(machine::addressed(&self.listed().await?, &self.locket))
    }

    /// Creates or changes the machine of `host` to match `configured`, using `provision` if its
    /// instance is created, or deletes the machine if `configured` is `None`. Performs each of
    /// [`machine::steps`] from `listed`, the project's resources as the plan read them, in order.
    ///
    /// # Panics
    ///
    /// Panics if the steps create the instance and `provision` is `None`. The steps create it only
    /// for a change that creates or replaces it, as [`machine::replaced`] decides from the same
    /// listing, and that change carries its provision.
    async fn converge(
        &self,
        listed: &machine::Listed,
        host: &str,
        configured: Option<&Machine>,
        mut provision: Option<Provision>,
    ) -> Result<()> {
        for step in &machine::steps(host, configured, listed, &self.locket)? {
            self.take(step, configured, &mut provision).await?;
        }
        Ok(())
    }

    /// Performs `step`, a step toward the state declared by `machine`, or toward the machine's
    /// deletion if `machine` is `None`. Only [`Step::ImportBoot`] reads `provision`, and it takes
    /// it: the boot image is its image, with its credential written on the ESP.
    ///
    /// # Panics
    ///
    /// Panics if `step` uploads or creates an instance and `machine` is `None`, which
    /// [`machine::steps`] never yields, or if it imports a boot image and `provision` is `None`
    /// ([`Project::converge`]).
    pub(crate) async fn take(
        &self,
        step: &Step,
        machine: Option<&Machine>,
        provision: &mut Option<Provision>,
    ) -> Result<()> {
        let configured =
            || machine.expect("steps upload and create an instance of a configured machine");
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
                let Provision { image, credential } = provision
                    .take()
                    .expect("steps import a boot image only for a change that carries a provision");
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
                        .and_then(|found| found.address)
                        .ok_or_else(|| Error::Unaddressed {
                            address: name.clone(),
                        })?;
                let instance = machine::insert(
                    configured(),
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
/// rule and snapshot schedule. A machine that is not configured exists while any of these
/// remains, so a deletion that failed part of the way is planned again ([`machine::remains`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Instances;

/// Returns `compared`, a thing a plan creates or changes to, as the machine it configures.
///
/// # Panics
///
/// Panics if `compared` is what remains of a machine, which no plan configures.
fn configured(compared: &Compared) -> &Machine {
    let configured = compared.machine();
    configured.expect("a plan creates or changes a machine only to its configuration")
}

impl Kind for Instances {
    type Account = Project;
    type Resource = Compared;
    type Content = Provision;
    type Listed = machine::Listed;

    fn resource(compared: &Compared) -> Resource {
        compared.resource()
    }

    fn as_configured(existing: &Compared, configured: &Compared) -> Compared {
        match (existing, configured) {
            (Compared::Machine(existing), Compared::Machine(configured)) => {
                Compared::Machine(machine::as_configured(existing, configured))
            }
            _ => existing.clone(),
        }
    }

    fn replaces(from: &Compared, to: &Compared) -> bool {
        match (from, to) {
            (Compared::Machine(from), Compared::Machine(to)) => machine::replaced(from, to),
            _ => false,
        }
    }

    /// Lists the locket's machines with an instance, and what remains of each machine that
    /// `configured` does not configure and whose instance is gone.
    async fn list(
        project: &Project,
        configured: &[Compared],
    ) -> schema::Result<(Vec<Found<Compared>>, machine::Listed)> {
        let listed = project.listed().await?;
        let machines: Vec<Machine> = (configured.iter())
            .filter_map(Compared::machine)
            .cloned()
            .collect();
        machine::check(&machines, &listed, &project.locket)?;
        let hosts: BTreeSet<&str> = configured.iter().map(Compared::host).collect();
        let existing = machine::machines(&listed, &project.locket).into_iter();
        let remains = machine::remains(&listed, &project.locket).into_iter();
        let remains = remains.filter(|remains| !hosts.contains(remains.host.as_str()));
        let existing = (existing.map(Compared::Machine)).chain(remains.map(Compared::Remains));
        Ok((existing.map(Found::owned).collect(), listed))
    }

    async fn create(
        project: &Project,
        listed: &machine::Listed,
        machine: &Compared,
        provision: Provision,
    ) -> schema::Result<()> {
        let machine = configured(machine);
        let converged = project.converge(listed, &machine.host, Some(machine), Some(provision));
        Ok(converged.await?)
    }

    async fn update(
        project: &Project,
        listed: &machine::Listed,
        _: &Compared,
        to: &Compared,
    ) -> schema::Result<()> {
        let to = configured(to);
        Ok(project.converge(listed, &to.host, Some(to), None).await?)
    }

    async fn replace(
        project: &Project,
        listed: &machine::Listed,
        _: &Compared,
        to: &Compared,
        provision: Provision,
    ) -> schema::Result<()> {
        let to = configured(to);
        let converged = project.converge(listed, &to.host, Some(to), Some(provision));
        Ok(converged.await?)
    }

    async fn delete(
        project: &Project,
        listed: &machine::Listed,
        machine: &Compared,
    ) -> schema::Result<()> {
        Ok(project.converge(listed, machine.host(), None, None).await?)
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

    async fn list(project: &Project, _: &[Stored]) -> schema::Result<(Vec<Found<Stored>>, ())> {
        let buckets = project.client.buckets().await?;
        let found = buckets
            .iter()
            .map(|listed| bucket::found(listed, &project.locket));
        Ok((found.collect(), ()))
    }

    async fn create(project: &Project, (): &(), stored: &Stored, (): ()) -> schema::Result<()> {
        let url = format!("{STORAGE}b?project={}", project.client.project());
        let body = bucket::insert(stored, &project.locket);
        let _: IgnoredAny = project.client.call(Method::POST, &url, Some(&body)).await?;
        Ok(())
    }

    async fn update(project: &Project, (): &(), from: &Stored, to: &Stored) -> schema::Result<()> {
        let change = bucket::change(from, to)?;
        let url = format!("{STORAGE}b/{}", to.name);
        let _: IgnoredAny = project
            .client
            .call(Method::PATCH, &url, Some(&change))
            .await?;
        Ok(())
    }

    async fn delete(project: &Project, (): &(), stored: &Stored) -> schema::Result<()> {
        let url = format!("{STORAGE}b/{}", stored.name);
        Ok(project.client.remove(&url).await?)
    }
}
