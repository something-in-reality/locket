//! `google-cloud`: makes machines and buckets in a Google Cloud project.
//!
//! It is granted `http` to `oauth2.googleapis.com`, `compute.googleapis.com` and
//! `storage.googleapis.com`, and `locket:blob/client`, through which it reads a machine's image.
//! It reads through `wasi:config` its settings `project`, the project's id, and
//! `service-account`, the JSON key of a service account with Compute Admin and Storage Admin in
//! the project, whose access token it takes for each request.
//!
//! A machine is a Compute Engine instance, `<locket>-<host>`, on the project's `default`
//! network with an ephemeral external address. Its boot disk is made from its image, which the
//! project keeps as `<locket>-<hash>` once imported; its credential is on a second disk, a FAT
//! volume labelled `locket`, which the host takes it from at its first boot. An image is
//! imported through a staging bucket, `<project>-<locket>-<host>`, deleted once the instance is
//! made. Its ports are admitted from anywhere by its firewall rule, `<locket>-<host>`. A bucket
//! is a Cloud Storage bucket. What the provider makes is labelled `locket` with
//! the locket's name, and what carries that label is what a plan holds.

use http::Method;
use locket::Principal;
use locket::bucket::Bucket;
use locket::machine::Machine;
use locket::provider::{Change, Outcome, Request, Response};
use provider::image::Image;
use provider::{Account, Failure};
use serde::de::IgnoredAny;
use serde_json::json;

use crate::archive::Archive;
use crate::client::{Client, STORAGE, Upload};
use crate::machine::{DISK, HOST, LOCKET, MACHINE_TYPE, ZONE};

mod archive;
mod auth;
mod bucket;
mod client;
mod machine;
mod wire;

locket::component! {
    "locket:machine/handler" => machines,
    "locket:bucket/handler" => buckets,
}

/// The setting that holds the project's id.
const PROJECT: &str = "project";

/// The setting that holds the service account's key.
const SERVICE_ACCOUNT: &str = "service-account";

/// The size of an upload's chunk.
const CHUNK: usize = 32 * Upload::QUANTUM;

/// The object of a staging bucket that holds the archive of a boot image.
const BOOT: &str = "disk.tar.gz";

/// The object of a staging bucket that holds the archive of a credential's volume.
const VOLUME: &str = "volume.tar.gz";

/// The status of an image that disks may be made from.
const READY: &str = "READY";

/// Handles a request of `locket:machine`.
async fn machines(_principal: Principal, request: Request<Machine>) -> locket::Result<Response<Machine>> {
    provider::handle(&GoogleCloud::new()?, request).await
}

/// Handles a request of `locket:bucket`.
async fn buckets(_principal: Principal, request: Request<Bucket>) -> locket::Result<Response<Bucket>> {
    provider::handle(&GoogleCloud::new()?, request).await
}

/// The project, for one request: its client, and the locket's name.
#[derive(Debug)]
struct GoogleCloud {
    client: Client,
    locket: String,
}

/// Returns the failure of an archive that failed to write.
fn archiving(error: std::io::Error) -> Failure {
    Failure::Refused(format!("failed to archive a disk: {error}"))
}

/// An archive being uploaded as it is written.
#[derive(Debug)]
struct Staged {
    upload: Upload,
    archive: Archive,
}

impl Staged {
    /// Writes the disk's next `bytes`, and uploads each whole chunk of the archive.
    async fn write(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        self.archive.write(bytes).map_err(archiving)?;
        while self.archive.pending() > CHUNK {
            self.upload.put(self.archive.take(CHUNK), false).await?;
        }
        Ok(())
    }

    /// Ends the archive, and uploads its rest.
    async fn finish(mut self) -> Result<(), Failure> {
        let rest = self.archive.finish().map_err(archiving)?;
        self.upload.put(rest, true).await
    }
}

impl GoogleCloud {
    /// Returns the project its settings name.
    fn new() -> locket::Result<GoogleCloud> {
        let key = auth::key(&provider::setting(SERVICE_ACCOUNT)?)?;
        Ok(GoogleCloud {
            client: Client::new(provider::setting(PROJECT)?, key),
            locket: provider::setting(locket::setting::LOCKET)?,
        })
    }

    /// Returns the staging bucket of `host`.
    fn staging(&self, host: &str) -> String {
        format!("{}-{}-{host}", self.client.project(), self.locket)
    }

    /// Begins the upload of the archive of a disk of `size` bytes as `object` of the bucket
    /// `bucket`.
    async fn stage(&self, bucket: &str, object: &str, size: u64) -> Result<Staged, Failure> {
        let archive = Archive::new(size).map_err(archiving)?;
        let upload = self.client.upload(bucket, object, archive::MEDIA_TYPE).await?;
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
    ) -> Result<(), Failure> {
        let mut image = json!({
            "name": name,
            "labels": labels,
            "rawDisk": { "source": format!("https://storage.googleapis.com/{bucket}/{object}") },
        });
        if let Some(architecture) = architecture {
            image["architecture"] = json!(architecture);
            image["guestOsFeatures"] = json!([{ "type": "UEFI_COMPATIBLE" }, { "type": "GVNIC" }]);
        }
        self.client.operate(Method::POST, &self.client.compute("global/images"), Some(&image)).await
    }

    /// Returns the name of the image `machine` boots, imported through the bucket `staging`
    /// where the project holds it not ready, and each other image the locket keeps of its
    /// architecture deleted.
    async fn boot(&self, machine: &Machine, staging: &str) -> Result<String, Failure> {
        let name = machine::image(&self.locket, &machine.image);
        let architecture = machine::architecture(machine.platform)?;
        let images = self.client.images().await?;
        match images.iter().find(|image| image.name == name) {
            Some(image) if image.status.as_deref() == Some(READY) => return Ok(name),
            Some(_) => self.client.delete(&self.client.compute(&format!("global/images/{name}"))).await?,
            None => {}
        }
        let mut image = Image::open(&WORLD, &machine.image).await?;
        let mut staged = self.stage(staging, BOOT, image.size()).await?;
        while let Some(bytes) = image.next().await? {
            staged.write(bytes).await?;
        }
        staged.finish().await?;
        self.import(&name, staging, BOOT, json!({ LOCKET: self.locket }), Some(architecture)).await?;
        let replaced = images.iter().filter(|image| {
            image.labels.get(LOCKET) == Some(&self.locket)
                && !image.labels.contains_key(HOST)
                && image.name != name
                && image.architecture.as_deref() == Some(architecture)
        });
        for image in replaced {
            self.client.delete(&self.client.compute(&format!("global/images/{}", image.name))).await?;
        }
        Ok(name)
    }

    /// Makes the instance of `machine` through the bucket `staging`, and returns it as the
    /// project holds it.
    async fn insert(&self, machine: &Machine, staging: &str) -> Result<wire::Instance, Failure> {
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
        let _: IgnoredAny = self.client.call(Method::POST, &buckets, Some(&bucket)).await?;
        let boot = self.boot(machine, staging).await?;
        let volume = machine::volume(&self.locket, &machine.host);
        let disk = provider::disk::volume(&machine.credential).map_err(archiving)?;
        let mut staged = self.stage(staging, VOLUME, disk.len() as u64).await?;
        staged.write(&disk).await?;
        staged.finish().await?;
        let labels = json!({ LOCKET: self.locket, HOST: machine.host });
        self.import(&volume, staging, VOLUME, labels, None).await?;
        let instance = machine::insert(machine, &self.locket, self.client.project(), &boot, &volume);
        let instances = self.client.compute(&format!("zones/{zone}/instances"));
        self.client.operate(Method::POST, &instances, Some(&instance)).await?;
        self.open(machine).await?;
        self.client.instance(zone, &machine::instance(&self.locket, &machine.host)).await
    }

    /// Returns the URL of the firewall rule of `host`.
    fn firewall(&self, host: &str) -> String {
        self.client.compute(&format!("global/firewalls/{}", machine::instance(&self.locket, host)))
    }

    /// Returns the firewall rule of `host`, where the locket made it.
    async fn rule(&self, host: &str) -> Result<Option<wire::Firewall>, Failure> {
        let rule: Option<wire::Firewall> = self.client.find(&self.firewall(host)).await?;
        match rule {
            Some(rule) if rule.description != Some(provider::mark(&self.locket)) => {
                Err(Failure::Refused(format!("firewall rule `{}` is not the locket's", rule.name)))
            }
            rule => Ok(rule),
        }
    }

    /// Makes the firewall rule of `machine` admit its ports: makes, changes or deletes it.
    async fn open(&self, machine: &Machine) -> Result<(), Failure> {
        let url = self.firewall(&machine.host);
        match (self.rule(&machine.host).await?, machine::firewall(machine, &self.locket)) {
            (None, None) => Ok(()),
            (None, Some(rule)) => {
                self.client.operate(Method::POST, &self.client.compute("global/firewalls"), Some(&rule)).await
            }
            (Some(_), Some(rule)) => self.client.operate(Method::PATCH, &url, Some(&rule)).await,
            (Some(_), None) => self.client.delete(&url).await,
        }
    }

    /// Deletes what making `host`'s instance staged: its credential's image, and its staging
    /// bucket with what it holds.
    async fn unstage(&self, host: &str) -> Result<(), Failure> {
        let volume = machine::volume(&self.locket, host);
        self.client.delete(&self.client.compute(&format!("global/images/{volume}"))).await?;
        let staging = self.staging(host);
        for object in [BOOT, VOLUME] {
            self.client.remove(&format!("{STORAGE}b/{staging}/o/{object}")).await?;
        }
        self.client.remove(&format!("{STORAGE}b/{staging}")).await
    }

    /// Makes `machine`, and returns it as the project holds it.
    async fn make(&self, machine: Machine) -> Result<Machine, Failure> {
        machine::stated(&machine)?;
        self.unstage(&machine.host).await?;
        let made = self.insert(&machine, &self.staging(&machine.host)).await;
        let unstaged = self.unstage(&machine.host).await;
        let instance = made?;
        unstaged?;
        self.held(&instance).await
    }

    /// Changes the machine `from` to `to`: its machine type, with the instance stopped, and the
    /// size of its boot disk, which only grows.
    async fn change(&self, from: Machine, to: Machine) -> Result<Machine, Failure> {
        machine::stated(&to)?;
        let host = &to.host;
        let zone = &to.settings[ZONE];
        let name = machine::instance(&self.locket, host);
        let size = |machine: &Machine| machine.settings.get(DISK).and_then(|disk| disk.parse::<u64>().ok());
        let grown = match (size(&from), size(&to)) {
            (Some(held), Some(stated)) if stated < held => {
                return Err(Failure::Refused(format!(
                    "the disk of machine `{host}` is {held} GiB, and a disk does not shrink"
                )));
            }
            (held, Some(stated)) if held != Some(stated) => Some(stated),
            _ => None,
        };
        let instance = self.client.compute(&format!("zones/{zone}/instances/{name}"));
        let machine_type = &to.settings[MACHINE_TYPE];
        if from.settings.get(MACHINE_TYPE) != Some(machine_type) {
            let set = json!({ "machineType": format!("zones/{zone}/machineTypes/{machine_type}") });
            self.client.operate(Method::POST, &format!("{instance}/stop"), None).await?;
            self.client.operate(Method::POST, &format!("{instance}/setMachineType"), Some(&set)).await?;
            self.client.operate(Method::POST, &format!("{instance}/start"), None).await?;
        }
        if let Some(size) = grown {
            let resize = self.client.compute(&format!("zones/{zone}/disks/{name}/resize"));
            let size = json!({ "sizeGb": size.to_string() });
            self.client.operate(Method::POST, &resize, Some(&size)).await?;
        }
        self.open(&to).await?;
        self.held(&self.client.instance(zone, &name).await?).await
    }

    /// Returns the machine `instance` is, with the ports its firewall rule admits.
    async fn held(&self, instance: &wire::Instance) -> Result<Machine, Failure> {
        let host = instance.labels.get(HOST).map_or("", String::as_str);
        let rule = self.rule(host).await?;
        machine::held(instance, &self.locket, rule.as_slice())
            .ok_or_else(|| Failure::Refused(format!("instance `{}` is not the locket's", instance.name)))
    }
}

impl Account<Machine> for GoogleCloud {
    async fn plan(&self, stated: Vec<Machine>) -> Result<Vec<Change<Machine>>, Failure> {
        let instances = self.client.instances().await?;
        let firewalls = self.client.firewalls().await?;
        let held = instances
            .iter()
            .filter_map(|instance| machine::held(instance, &self.locket, &firewalls))
            .collect();
        machine::plan(stated, held)
    }

    async fn apply(&self, change: Change<Machine>) -> Result<Outcome<Machine>, Failure> {
        match change {
            Change::Create(machine) => Ok(Outcome::Made(self.make(machine).await?)),
            Change::Update { from, to } => Ok(Outcome::Made(self.change(from, to).await?)),
            Change::Delete(machine) => {
                let zone = machine.settings.get(ZONE).ok_or_else(|| {
                    Failure::Refused(format!("machine `{}` states no `{ZONE}`", machine.host))
                })?;
                let name = machine::instance(&self.locket, &machine.host);
                let url = self.client.compute(&format!("zones/{zone}/instances/{name}"));
                if let Some(instance) = self.client.find::<wire::Instance>(&url).await? {
                    self.held(&instance).await?;
                    self.client.delete(&url).await?;
                }
                if self.rule(&machine.host).await?.is_some() {
                    self.client.delete(&self.firewall(&machine.host)).await?;
                }
                Ok(Outcome::Deleted)
            }
        }
    }
}

impl Account<Bucket> for GoogleCloud {
    async fn plan(&self, stated: Vec<Bucket>) -> Result<Vec<Change<Bucket>>, Failure> {
        let stated = stated.iter().map(bucket::stated).collect::<Result<Vec<_>, _>>()?;
        let buckets = self.client.buckets().await?;
        let held = buckets.iter().filter_map(|held| bucket::held(held, &self.locket)).collect();
        Ok(bucket::plan(stated, held))
    }

    async fn apply(&self, change: Change<Bucket>) -> Result<Outcome<Bucket>, Failure> {
        let unheld = |name: &str| Failure::Refused(format!("bucket `{name}` is not the locket's"));
        match change {
            Change::Create(stated) => {
                let stated = bucket::stated(&stated)?;
                let url = format!("{STORAGE}b?project={}", self.client.project());
                let made: wire::Bucket =
                    self.client.call(Method::POST, &url, Some(&bucket::insert(&stated, &self.locket))).await?;
                bucket::held(&made, &self.locket).map(Outcome::Made).ok_or_else(|| unheld(&made.name))
            }
            Change::Update { from, to } => {
                let to = bucket::stated(&to)?;
                if from.settings.get(bucket::LOCATION) != to.settings.get(bucket::LOCATION) {
                    return Err(Failure::Refused(format!("bucket `{}` keeps the location it was made in", to.name)));
                }
                let url = format!("{STORAGE}b/{}", to.name);
                let class = json!({ "storageClass": to.settings[bucket::STORAGE_CLASS] });
                let made: wire::Bucket = self.client.call(Method::PATCH, &url, Some(&class)).await?;
                bucket::held(&made, &self.locket).map(Outcome::Made).ok_or_else(|| unheld(&made.name))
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
