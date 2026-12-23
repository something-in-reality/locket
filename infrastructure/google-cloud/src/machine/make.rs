//! Makes each step of a machine's plan with Compute Engine and Cloud Storage. A step that was made before
//! changes nothing.

use bytes::Bytes;
use http::Method;
use infrastructure::disk;
use infrastructure::http::json;
use locket::key;
use locket::schema::declaration::{Ports, credential};
use locket::schema::{self, Name};
use maker::Permit;
use serde::de::IgnoredAny;
use serde_json::{Value, json};

use super::found::{HOST, LOCKET, Locket, PLATFORM, architecture};
use super::{Step, Wanted, disk_type};
use crate::archive::{Archive, MEDIA_TYPE};
use crate::client::{Client, STORAGE, Upload};
use crate::error::{Error, Result};
use crate::wire::{self, Operation};

/// The MTU of the locket's network, which an iroh endpoint's largest packets need.
const MTU: u16 = 1500;

/// The object of a staging bucket that is the archive of a boot disk.
const ARCHIVE: &str = "disk.tar.gz";

/// The size of an upload's chunk.
const CHUNK: usize = 32 * Upload::QUANTUM;

/// The project in which machines are made, as one step writes to it.
pub(crate) struct Making<'a> {
    pub(crate) client: &'a Client,
    pub(crate) locket: &'a Locket,
    pub(crate) permit: &'a Permit,
}

impl Making<'_> {
    /// Makes `step`.
    ///
    /// # Errors
    ///
    /// Returns the error of Google's APIs, or of the image that a disk is made from.
    pub(crate) async fn make(&self, step: &Step) -> Result<()> {
        match step {
            Step::MakeNetwork => {
                // In auto mode, a network has a subnet in each region.
                let network = json!({
                    "name": self.locket.name,
                    "description": self.locket.owner(),
                    "autoCreateSubnetworks": true,
                    "mtu": MTU,
                });
                self.post("global/networks", &network).await
            }
            Step::DeleteNetwork => self.delete(&self.network()).await,
            Step::Reserve { host, region } => {
                let address = json!({
                    "name": self.locket.machine(host),
                    "description": self.locket.owner(),
                    "addressType": "EXTERNAL",
                    "networkTier": "PREMIUM",
                });
                self.post(&format!("regions/{region}/addresses"), &address)
                    .await
            }
            Step::Release { host, region } => self.delete(&self.address(host, region)).await,
            Step::Stage { host, wanted } => self.stage(host, wanted).await,
            Step::Unstage { host } => {
                let bucket = self.locket.staging(self.client.project(), host);
                self.client
                    .remove(self.permit, &format!("{STORAGE}b/{bucket}/o/{ARCHIVE}"))
                    .await?;
                self.client
                    .remove(self.permit, &format!("{STORAGE}b/{bucket}"))
                    .await?;
                // Last, so that a failure of the others does not repeat it.
                self.delete(&self.boot(host)).await
            }
            Step::Insert { host, wanted } => self.insert(host, wanted).await,
            Step::Delete { host, zone } => self.delete(&self.instance(host, zone.as_str())).await,
            Step::Retype {
                host,
                zone,
                machine_type,
            } => {
                let instance = self.instance(host, zone.as_str());
                let machine_type = format!("zones/{zone}/machineTypes/{machine_type}");
                let body = json!({ "machineType": machine_type });
                self.post(&format!("{instance}/stop"), &Value::Null).await?;
                let retyped = self
                    .post(&format!("{instance}/setMachineType"), &body)
                    .await;
                // A zone may lack the type. The instance then runs with the one it has.
                let started = self.post(&format!("{instance}/start"), &Value::Null).await;
                starting(host, started).and(retyped)
            }
            Step::Start { host, zone } => {
                let instance = self.instance(host, zone.as_str());
                let started = self.post(&format!("{instance}/start"), &Value::Null).await;
                starting(host, started)
            }
            Step::Resize { host, zone, gib } => {
                let disk = format!("zones/{zone}/disks/{}/resize", self.locket.machine(host));
                self.post(&disk, &json!({ "sizeGb": gib.to_string() }))
                    .await
            }
            Step::Admit {
                host,
                ports,
                exists,
            } => {
                let rule = self.rule(host, ports);
                if *exists {
                    let url = self.client.compute(&self.firewall(host));
                    (self.client)
                        .operate::<Operation>(self.permit, Method::PATCH, &url, json(&rule))
                        .await
                } else {
                    self.post("global/firewalls", &rule).await
                }
            }
            Step::Close { host } => self.delete(&self.firewall(host)).await,
        }
    }

    /// Imports the boot image of the machine of `host`: its disk, archived in a staging bucket of the
    /// machine's region, from which Compute Engine makes an image. An image that is there but cannot be used
    /// is replaced.
    async fn stage(&self, host: &str, wanted: &Wanted) -> Result<()> {
        let platform = wanted.platform;
        let architecture = architecture(platform).ok_or(Error::Platform(platform))?;
        let name: Name = host.parse().map_err(schema::Error::from)?;
        let sealed = key::open::open(credential(&name)).await?;
        let sealed = sealed.ok_or_else(|| Error::Uncredentialed(host.to_owned()))?;
        let unread = |source| Error::Image {
            host: host.to_owned(),
            source,
        };
        let image = &wanted.image;
        let mut disk = disk::fetch(&image.url, image.digest, &sealed)
            .await
            .map_err(unread)?;

        let bucket = self.locket.staging(self.client.project(), host);
        let body = json!({
            "name": bucket,
            "location": wanted.settings.zone.region(),
            "labels": { LOCKET: self.locket.label(), HOST: host },
            "iamConfiguration": {
                "uniformBucketLevelAccess": { "enabled": true },
                "publicAccessPrevention": "enforced",
            },
            "softDeletePolicy": { "retentionDurationSeconds": "0" },
        });
        if self
            .client
            .find::<IgnoredAny>(&format!("{STORAGE}b/{bucket}"))
            .await?
            .is_none()
        {
            let buckets = format!("{STORAGE}b?project={}", self.client.project());
            self.client
                .write(self.permit, Method::POST, &buckets, json(&body))
                .await?;
        }
        let upload = self
            .client
            .upload(self.permit, &bucket, ARCHIVE, MEDIA_TYPE)
            .await?;
        let archive = Archive::new(disk.size()).map_err(Error::Archive)?;
        let mut staged = Staged {
            upload,
            archive,
            written: 0,
        };
        while let Some((at, run)) = disk.next().await.map_err(unread)? {
            staged.write_at(at, &run).await?;
        }
        staged.write_at(disk.size(), &[]).await?;
        staged.finish().await?;

        self.delete(&self.boot(host)).await?;
        let source = format!("https://storage.googleapis.com/{bucket}/{ARCHIVE}");
        let image = json!({
            "name": self.locket.boot(host),
            "labels": { LOCKET: self.locket.label() },
            "rawDisk": { "source": source },
            "architecture": architecture,
            "guestOsFeatures": [{ "type": "UEFI_COMPATIBLE" }, { "type": "GVNIC" }],
        });
        self.post("global/images", &image).await
    }

    /// Makes the instance of `host`, at its address, with its disk from its boot image.
    async fn insert(&self, host: &str, wanted: &Wanted) -> Result<()> {
        let settings = &wanted.settings;
        let (zone, machine_type) = (&settings.zone, &settings.machine_type);
        let name = self.locket.machine(host);
        let url = self.client.compute(&self.address(host, zone.region()));
        let address: Option<wire::Address> = self.client.find(&url).await?;
        let address = address.and_then(|address| address.address);
        let address = address.ok_or_else(|| Error::Unaddressed {
            address: name.clone(),
        })?;
        let disk_type = disk_type(machine_type);
        let mut disk = json!({
            "diskName": name,
            "diskType": format!("zones/{zone}/diskTypes/{disk_type}"),
            "sourceImage": format!("projects/{}/{}", self.client.project(), self.boot(host)),
        });
        if let Some(gib) = settings.disk {
            disk["diskSizeGb"] = json!(gib.to_string());
        }
        let instance = json!({
            "name": name,
            "machineType": format!("zones/{zone}/machineTypes/{machine_type}"),
            "labels": {
                LOCKET: self.locket.label(),
                HOST: host,
                PLATFORM: wanted.platform.to_string(),
            },
            "tags": { "items": [name] },
            "disks": [{ "boot": true, "autoDelete": true, "initializeParams": disk }],
            "networkInterfaces": [{
                "network": self.network(),
                "nicType": "GVNIC",
                "accessConfigs": [{
                    "name": "external",
                    "type": "ONE_TO_ONE_NAT",
                    "natIP": address,
                    "networkTier": "PREMIUM",
                }],
            }],
            "shieldedInstanceConfig": { "enableSecureBoot": false },
        });
        self.post(&format!("zones/{zone}/instances"), &instance)
            .await
    }

    /// Returns the firewall rule that admits `ports` to the machine of `host` from any address.
    fn rule(&self, host: &str, ports: &Ports) -> Value {
        let allowed = [("tcp", &ports.tcp), ("udp", &ports.udp)];
        let allowed = allowed.into_iter().filter(|(_, ports)| !ports.is_empty());
        let allowed = allowed.map(|(protocol, ports)| {
            let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
            json!({ "IPProtocol": protocol, "ports": ports })
        });
        let name = self.locket.machine(host);
        json!({
            "name": name,
            "description": self.locket.owner(),
            "network": self.network(),
            "direction": "INGRESS",
            "sourceRanges": ["0.0.0.0/0"],
            "targetTags": [name],
            "allowed": allowed.collect::<Vec<_>>(),
        })
    }

    /// Returns the path of the locket's network below the project.
    fn network(&self) -> String {
        format!("global/networks/{}", self.locket.name)
    }

    /// Returns the path of the address of `host` in `region`.
    fn address(&self, host: &str, region: &str) -> String {
        format!("regions/{region}/addresses/{}", self.locket.machine(host))
    }

    /// Returns the path of the firewall rule of `host`.
    fn firewall(&self, host: &str) -> String {
        format!("global/firewalls/{}", self.locket.machine(host))
    }

    /// Returns the path of the boot image of `host`.
    fn boot(&self, host: &str) -> String {
        format!("global/images/{}", self.locket.boot(host))
    }

    /// Returns the path of the instance of `host` in `zone`.
    fn instance(&self, host: &str, zone: &str) -> String {
        format!("zones/{zone}/instances/{}", self.locket.machine(host))
    }

    /// Posts `body` to `path` of the project, and waits for the operation that it begins.
    async fn post(&self, path: &str, body: &Value) -> Result<()> {
        let body = if body.is_null() {
            Bytes::new()
        } else {
            json(body)
        };
        let url = self.client.compute(path);
        self.client
            .operate::<Operation>(self.permit, Method::POST, &url, body)
            .await
    }

    /// Deletes `path` of the project, if it is there, and waits for the operation that it begins.
    async fn delete(&self, path: &str) -> Result<()> {
        self.client
            .delete(self.permit, &self.client.compute(path))
            .await
    }
}

/// Returns `started`, the result of starting the instance of `host`, with its error as one of starting.
fn starting(host: &str, started: Result<()>) -> Result<()> {
    started.map_err(|error| Error::Start {
        host: host.to_owned(),
        source: Box::new(error),
    })
}

/// An archive that is uploaded as it is written.
struct Staged {
    upload: Upload,
    archive: Archive,
    /// The disk's bytes written.
    written: u64,
}

impl Staged {
    /// Writes the disk's bytes `bytes` at `at`, after zeros from the end of those written.
    async fn write_at(&mut self, at: u64, bytes: &[u8]) -> Result<()> {
        static ZEROS: [u8; 1 << 16] = [0; 1 << 16];
        while self.written < at {
            let length = (at - self.written).min(ZEROS.len() as u64) as usize;
            self.write(&ZEROS[..length]).await?;
        }
        self.write(bytes).await
    }

    /// Writes the disk's next `bytes`, and uploads each complete chunk of the archive.
    async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.archive.write(bytes).map_err(Error::Archive)?;
        self.written += bytes.len() as u64;
        while self.archive.pending() > CHUNK {
            self.upload.put(self.archive.take(CHUNK)).await?;
        }
        Ok(())
    }

    /// Ends the archive, and uploads the rest of it.
    async fn finish(self) -> Result<()> {
        let rest = self.archive.finish().map_err(Error::Archive)?;
        self.upload.finish(rest).await
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::Transient as _;

    use super::*;

    #[test]
    fn a_machine_that_does_not_start_is_started_again() {
        let failure = "ZONE_RESOURCE_POOL_EXHAUSTED: the zone lacks the resources".to_owned();
        let error = Error::Operation(failure);
        assert!(!error.is_transient());
        let error = starting("forge", Err(error)).expect_err("it does not start");
        assert!(error.is_transient());
    }
}
