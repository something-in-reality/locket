//! The Google Cloud project, as accessed by one request: its machines and its buckets.
//!
//! A machine is created or changed in three parts: [`Project::listed`] reads the project's
//! resources, [`machine::steps`] computes the steps that create or change the machine, and
//! [`Project::take`] performs each step.

use bytes::Bytes;
use http::Method;
use infrastructure::http::json;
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
use crate::machine::{Changed, Compared, LOCKET, Locket, Machine, Step};
use crate::pool::{self, Binding, Pool};
use crate::wire::{Aggregated, Key, Operation};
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
            self.upload.put(self.archive.take(CHUNK)).await?;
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
    async fn finish(self) -> Result<()> {
        let rest = self.archive.finish().map_err(Error::Archive)?;
        self.upload.finish(rest).await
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

    /// Imports the archive `object` in the bucket `bucket` as the image `name`, labelled with the
    /// locket's id and bootable on `architecture` with UEFI and gVNIC.
    async fn import(
        &self,
        name: &str,
        bucket: &str,
        object: &str,
        architecture: &str,
    ) -> Result<()> {
        let image = json!({
            "name": name,
            "labels": { LOCKET: self.locket.label() },
            "rawDisk": { "source": format!("https://storage.googleapis.com/{bucket}/{object}") },
            "architecture": architecture,
            "guestOsFeatures": [{ "type": "UEFI_COMPATIBLE" }, { "type": "GVNIC" }],
        });
        let images = self.client.compute("global/images");
        (self.client)
            .operate::<Operation>(Method::POST, &images, json(&image))
            .await
    }

    /// Deletes the image `name`. Succeeds if it does not exist.
    async fn delete_image(&self, name: &str) -> Result<()> {
        let url = self.client.compute(&format!("global/images/{name}"));
        self.client.delete(&url).await
    }

    /// Returns the project's Cloud Storage buckets.
    async fn buckets(&self) -> Result<Vec<wire::Bucket>> {
        let url = format!("{STORAGE}b?project={}", self.client.project());
        self.client.list::<Vec<_>>(&url).await
    }

    /// Returns the project's resources that make up the locket's machines.
    async fn listed(&self) -> Result<machine::Listed> {
        let client = &self.client;
        Ok(machine::Listed {
            project: self.client.project().to_owned(),
            instances: client
                .list::<Aggregated<_>>(&client.aggregated("instances"))
                .await?,
            firewalls: client
                .list::<Vec<_>>(&client.compute("global/firewalls"))
                .await?,
            addresses: client
                .list::<Aggregated<_>>(&client.aggregated("addresses"))
                .await?,
            disks: client
                .list::<Aggregated<_>>(&client.aggregated("disks"))
                .await?,
            policies: (client.list::<Aggregated<_>>(&client.aggregated("resourcePolicies")))
                .await?,
            networks: client
                .list::<Vec<_>>(&client.compute("global/networks"))
                .await?,
            images: client
                .list::<Vec<_>>(&client.compute("global/images"))
                .await?,
            buckets: self.buckets().await?,
        })
    }

    /// Returns each machine the locket created, with the addresses the project assigned to it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Infrastructure`] if the project cannot be read.
    pub(crate) async fn machines(&self) -> Result<Vec<machines::Existing>> {
        Ok(machine::addressed(&self.listed().await?, &self.locket))
    }

    /// Makes `change`, using `provision` if it creates an instance. Performs each of
    /// [`machine::steps`] from `listed`, the project's resources as the plan read them, in order.
    /// Where a stopped instance's machine type cannot be set, the instance is started with the type
    /// it has before the error is returned.
    ///
    /// # Panics
    ///
    /// Panics if the steps create the instance and `provision` is `None`. The steps create it only
    /// for a change that creates or replaces it, which carries its provision.
    async fn converge(
        &self,
        listed: &machine::Listed,
        change: Changed<'_>,
        mut provision: Option<Provision>,
    ) -> Result<()> {
        for step in &machine::steps(change, listed, &self.locket)? {
            let taken = self.take(step, &mut provision).await;
            if let (Err(_), Step::SetMachineType { zone, name, .. }) = (&taken, step) {
                let (zone, name) = (zone.clone(), name.clone());
                let started = self.take(&Step::Start { zone, name }, &mut None).await;
                if let Err(error) = started {
                    eprintln!("a machine whose type was not changed is left stopped: {error}");
                }
            }
            taken?;
        }
        Ok(())
    }

    /// Performs `step`. Only [`Step::ImportBoot`] reads `provision`, and it takes it: the boot
    /// image is its image, with its credential written on the ESP.
    ///
    /// # Panics
    ///
    /// Panics if `step` imports a boot image and `provision` is `None` ([`Project::converge`]).
    pub(crate) async fn take(&self, step: &Step, provision: &mut Option<Provision>) -> Result<()> {
        let client = &self.client;
        let compute = |path: &str| client.compute(path);
        match step {
            Step::MakeNetwork(body) => {
                let networks = compute("global/networks");
                client
                    .operate::<Operation>(Method::POST, &networks, json(body))
                    .await
            }
            Step::Reserve { region, address } => {
                let addresses = compute(&format!("regions/{region}/addresses"));
                client
                    .operate::<Operation>(Method::POST, &addresses, json(address))
                    .await
            }
            Step::Release { region, name } => {
                let address = compute(&format!("regions/{region}/addresses/{name}"));
                client.delete(&address).await
            }
            Step::MakeBucket(body) => {
                let buckets = format!("{STORAGE}b?project={}", client.project());
                let _: IgnoredAny = client.call(Method::POST, &buckets, json(body)).await?;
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
                self.import(name, bucket, BOOT, architecture).await
            }
            Step::Insert {
                name,
                machine,
                boot,
            } => {
                let zone = &machine.settings.zone;
                let url = compute(&format!("regions/{}/addresses/{name}", zone.region()));
                let address: Option<wire::Address> = client.find(&url).await?;
                let address =
                    address
                        .and_then(|found| found.address)
                        .ok_or_else(|| Error::Unaddressed {
                            address: name.clone(),
                        })?;
                let instance =
                    machine::insert(machine, &self.locket, client.project(), boot, &address);
                let instances = compute(&format!("zones/{zone}/instances"));
                client
                    .operate::<Operation>(Method::POST, &instances, json(&instance))
                    .await
            }
            Step::Stop { zone, name } => {
                let stop = compute(&format!("zones/{zone}/instances/{name}/stop"));
                client
                    .operate::<Operation>(Method::POST, &stop, Bytes::new())
                    .await
            }
            Step::SetMachineType {
                zone,
                name,
                machine_type,
            } => {
                let set = compute(&format!("zones/{zone}/instances/{name}/setMachineType"));
                let machine_type = format!("zones/{zone}/machineTypes/{machine_type}");
                let body = json!({ "machineType": machine_type });
                client
                    .operate::<Operation>(Method::POST, &set, json(&body))
                    .await
            }
            Step::Start { zone, name } => {
                let start = compute(&format!("zones/{zone}/instances/{name}/start"));
                client
                    .operate::<Operation>(Method::POST, &start, Bytes::new())
                    .await
            }
            Step::DeleteInstance { zone, name } => {
                let instance = compute(&format!("zones/{zone}/instances/{name}"));
                client.delete(&instance).await
            }
            Step::Resize { zone, name, gib } => {
                let resize = compute(&format!("zones/{zone}/disks/{name}/resize"));
                let size = json!({ "sizeGb": gib.to_string() });
                client
                    .operate::<Operation>(Method::POST, &resize, json(&size))
                    .await
            }
            Step::MakeRule(rule) => {
                let firewalls = compute("global/firewalls");
                client
                    .operate::<Operation>(Method::POST, &firewalls, json(rule))
                    .await
            }
            Step::ChangeRule { name, rule: body } => {
                let rule = compute(&format!("global/firewalls/{name}"));
                client
                    .operate::<Operation>(Method::PATCH, &rule, json(body))
                    .await
            }
            Step::DeleteRule(name) => {
                let rule = compute(&format!("global/firewalls/{name}"));
                client.delete(&rule).await
            }
            Step::MakeSchedule {
                region,
                policy: body,
            } => {
                let policies = compute(&format!("regions/{region}/resourcePolicies"));
                client
                    .operate::<Operation>(Method::POST, &policies, json(body))
                    .await
            }
            Step::ChangeSchedule {
                policy,
                schedule: body,
            } => {
                let policy = compute(policy);
                client
                    .operate::<Operation>(Method::PATCH, &policy, json(body))
                    .await
            }
            Step::Attach { zone, disk, policy } => {
                let attach = compute(&format!("zones/{zone}/disks/{disk}/addResourcePolicies"));
                let policies = json!({ "resourcePolicies": [policy] });
                client
                    .operate::<Operation>(Method::POST, &attach, json(&policies))
                    .await
            }
            Step::Detach { zone, disk, policy } => {
                let detach = compute(&format!("zones/{zone}/disks/{disk}/removeResourcePolicies"));
                let policies = json!({ "resourcePolicies": [policy] });
                client
                    .operate::<Operation>(Method::POST, &detach, json(&policies))
                    .await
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

impl Kind for Instances {
    type Account = Project;
    type Configured = Machine;
    type Existing = Compared;
    type Content = Provision;
    type Listed = machine::Listed;

    fn resource(compared: &Compared) -> Resource {
        compared.resource()
    }

    fn as_configured(existing: &Compared, configured: &Machine) -> Compared {
        match existing {
            Compared::Machine(existing) => {
                Compared::Machine(machine::as_configured(existing, configured))
            }
            Compared::Remains(_) | Compared::Foreign(_) => existing.clone(),
        }
    }

    /// Returns whether changing `from` to `to` replaces its instance ([`machine::replaced`]).
    /// What remains of a machine, or what the locket did not create, is never changed in place.
    fn replaces(from: &Compared, to: &Machine) -> schema::Result<bool> {
        match from {
            Compared::Machine(from) => Ok(machine::replaced(from, to)?),
            Compared::Remains(_) | Compared::Foreign(_) => Ok(false),
        }
    }

    /// Lists the project's machines as [`machine::found`] reads them.
    async fn list(
        project: &Project,
        configured: &[Machine],
    ) -> schema::Result<(Vec<Found<Compared>>, machine::Listed)> {
        let listed = project.listed().await?;
        Ok((machine::found(configured, &listed, &project.locket), listed))
    }

    async fn create(
        project: &Project,
        listed: &machine::Listed,
        machine: &Machine,
        provision: Provision,
    ) -> schema::Result<()> {
        let created = Changed::Create(machine);
        Ok(project.converge(listed, created, Some(provision)).await?)
    }

    async fn update(
        project: &Project,
        listed: &machine::Listed,
        from: &Compared,
        to: &Machine,
    ) -> schema::Result<()> {
        let updated = Changed::Update(from, to);
        Ok(project.converge(listed, updated, None).await?)
    }

    async fn replace(
        project: &Project,
        listed: &machine::Listed,
        from: &Compared,
        to: &Machine,
        provision: Provision,
    ) -> schema::Result<()> {
        let replaced = Changed::Replace(from, to);
        Ok(project.converge(listed, replaced, Some(provision)).await?)
    }

    async fn delete(
        project: &Project,
        listed: &machine::Listed,
        machine: &Compared,
    ) -> schema::Result<()> {
        let deleted = Changed::Delete(machine);
        Ok(project.converge(listed, deleted, None).await?)
    }
}

/// What the project's buckets need: each bucket, the locket's workload identity pool, and each
/// writer's binding to its bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Stores {
    /// A Cloud Storage bucket.
    Bucket(Stored),
    /// The locket's workload identity pool, with a provider for each writer.
    Pool(Pool),
    /// A writer's binding to its bucket.
    Binding(Binding),
}

/// The project's buckets for hosts' services and the locket, each a Cloud Storage bucket, with the
/// workload identity pool and bindings through which their writers write them ([`pool`]).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Buckets;

impl Kind for Buckets {
    type Account = Project;
    type Configured = Stores;
    type Existing = Stores;
    type Content = ();
    type Listed = pool::Deleted;

    fn resource(stores: &Stores) -> Resource {
        match stores {
            Stores::Bucket(stored) => bucket::resource(stored),
            Stores::Pool(pool) => pool::resource(pool),
            Stores::Binding(binding) => pool::bound(binding),
        }
    }

    /// Lists the project's buckets, the locket's pool, and the bindings of the buckets that
    /// `configured` binds.
    async fn list(
        project: &Project,
        configured: &[Stores],
    ) -> schema::Result<(Vec<Found<Stores>>, pool::Deleted)> {
        let buckets = project.buckets().await?;
        let buckets = (buckets.iter()).map(|listed| bucket::found(listed, &project.locket));
        let (pool, deleted) = pool::listed(project).await?;
        let bound = configured.iter().filter_map(|stores| match stores {
            Stores::Binding(binding) => Some(binding),
            Stores::Bucket(_) | Stores::Pool(_) => None,
        });
        let bindings = pool::bindings_of(project, bound).await?;
        let found = (buckets.map(|found| found.map(Stores::Bucket)))
            .chain(pool.map(|found| found.map(Stores::Pool)))
            .chain(bindings.into_iter().map(|found| found.map(Stores::Binding)));
        Ok((found.collect(), deleted))
    }

    async fn create(
        project: &Project,
        deleted: &pool::Deleted,
        stores: &Stores,
        (): (),
    ) -> schema::Result<()> {
        match stores {
            Stores::Bucket(stored) => {
                let url = format!("{STORAGE}b?project={}", project.client.project());
                let body = bucket::insert(stored, &project.locket);
                let _: IgnoredAny = project.client.call(Method::POST, &url, json(&body)).await?;
            }
            Stores::Pool(pool) => pool::create(project, deleted, pool).await?,
            Stores::Binding(binding) => pool::bind(project, binding).await?,
        }
        Ok(())
    }

    /// Changes `from` to `to`: a bucket's storage class, the pool's providers, or a writer's
    /// binding.
    ///
    /// # Errors
    ///
    /// The error of [`bucket::moved`] for a bucket whose location would change, and the errors of
    /// the requests.
    ///
    /// # Panics
    ///
    /// Panics if `from` and `to` are of different kinds. A plan updates a thing only from one of
    /// its own kind and name.
    async fn update(
        project: &Project,
        deleted: &pool::Deleted,
        from: &Stores,
        to: &Stores,
    ) -> schema::Result<()> {
        match (from, to) {
            (Stores::Bucket(from), Stores::Bucket(to)) => {
                bucket::moved(from, to)?;
                let url = format!("{STORAGE}b/{}", to.name);
                let class = json!({ "storageClass": to.class });
                let _: IgnoredAny = project
                    .client
                    .call(Method::PATCH, &url, json(&class))
                    .await?;
            }
            (Stores::Pool(from), Stores::Pool(to)) => {
                pool::update(project, deleted, from, to).await?
            }
            (Stores::Binding(_), Stores::Binding(binding)) => pool::bind(project, binding).await?,
            (from, to) => unreachable!("a plan updates {from:?} to {to:?}, of another kind"),
        }
        Ok(())
    }

    async fn delete(project: &Project, _: &pool::Deleted, stores: &Stores) -> schema::Result<()> {
        match stores {
            Stores::Bucket(stored) => {
                let url = format!("{STORAGE}b/{}", stored.name);
                project.client.remove(&url).await?;
            }
            Stores::Pool(_) => pool::delete(project).await?,
            Stores::Binding(binding) => pool::unbind(project, binding).await?,
        }
        Ok(())
    }
}
