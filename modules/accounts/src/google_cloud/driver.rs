//! [`Compute`]: the driver of the machines of kind `google-cloud`, each a Compute Engine instance.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Seek as _, SeekFrom, Write as _};

use async_trait::async_trait;
use google_cloud_compute_v1::model;
use identity::Credential;
use provider::{Driver, Host, Image, Machine, Reach};
use secrecy::SecretString;

use super::instance::{Boot, CREATION, Spec};
use super::kinds::InstanceState;
use super::table::Machine as Table;
use super::{Client, Endpoints, Locket, Project, Store};
use crate::engine::{bounded, differences};
use crate::http::{Call, Failure};
use crate::locket::GOOGLE_CLOUD;

/// The port a new machine's SSH server listens on, the way in before it joins the locket.
const SSH: u16 = 22;

/// The label of a volume that carries a credential, which a host's system finds it by.
const VOLUME_LABEL: &[u8; 11] = b"locket     ";

/// The size of a volume that carries a credential, a FAT12 volume with room for the one file.
const VOLUME: u64 = 1 << 20;

/// The machines of kind `google-cloud`: each host's Compute Engine instance, `<locket>-<host>`, in
/// the project, zone and machine type its [`Machine`](super::Machine) table states.
///
/// [`Driver::create`] makes the instance from the host's image, kept in the project as
/// `<locket>-<digest>` once imported, or from the snapshot its table's `restore` names, with the
/// host's credential on a volume its first boot takes it from; the network, address, firewall
/// rule and snapshot schedule it is made with are the provider's, applied before
/// ([`Accounts`](crate::Accounts)), which also sets in place, replaces and deletes a made
/// instance. [`Driver::observe`] says what differs between the instance and its table, and
/// [`Driver::reach`] opens TCP to its SSH server at its address.
///
/// It is opened by [`Accounts::compute`](crate::Accounts::compute) for one locket.
#[derive(Debug)]
pub struct Compute {
    locket: Locket,
    /// The project of the locket's bucket, whose store hosts run as its service account.
    store: Option<String>,
    /// The locket's store hosts.
    hosts: Vec<identity::Name>,
    projects: BTreeMap<String, Project>,
    key: Result<SecretString, Failure>,
    endpoints: Endpoints,
}

impl Compute {
    /// Returns the driver of `locket`'s machines in `projects`, reached with the token `key`
    /// against `endpoints`.
    ///
    /// # Errors
    ///
    /// [`Error::Table`](crate::Error::Table) when the locket's `bucket` of kind `google-cloud`
    /// does not read.
    pub(crate) fn new(
        locket: &provider::Locket,
        projects: BTreeMap<String, Project>,
        key: Result<SecretString, Failure>,
        endpoints: Endpoints,
    ) -> Result<Compute, crate::Error> {
        let store = match (locket.bucket.as_ref()).filter(|table| table.kind == GOOGLE_CLOUD) {
            Some(table) => {
                let store: Store =
                    table
                        .value
                        .clone()
                        .try_into()
                        .map_err(|source| crate::Error::Table {
                            owner: String::from("[locket] bucket"),
                            source,
                        })?;
                Some(store.project)
            }
            None => None,
        };
        Ok(Compute {
            locket: Locket {
                name: locket.name.to_string(),
                id: locket.id.to_z32(),
            },
            store,
            hosts: locket.store.clone(),
            projects,
            key,
            endpoints,
        })
    }

    /// Returns `host`'s machine table, the project's client, and the instance's name.
    fn open(&self, host: &Host) -> provider::Result<(super::Host, Client, String)> {
        let refused = |source: Box<dyn std::error::Error + Send + Sync>| provider::Error::Refused {
            what: format!("host `{}`", host.name),
            source,
        };
        let table = (host.machine.as_ref())
            .filter(|table| table.kind == GOOGLE_CLOUD)
            .ok_or_else(|| refused(format!("no machine of kind `{GOOGLE_CLOUD}`").into()))?;
        let machine: Table = table
            .value
            .clone()
            .try_into()
            .map_err(|error: toml::de::Error| refused(Box::new(error)))?;
        let project = self.projects.get(&machine.project).ok_or_else(|| {
            refused(Box::new(crate::Error::Project {
                owner: format!("host `{}`", host.name),
                project: machine.project.clone(),
            }))
        })?;
        let store =
            self.hosts.contains(&host.name) && self.store.as_ref() == Some(&machine.project);
        let declared = super::Host::new(host, machine, store);
        let client = Client::new(
            &declared.project,
            self.locket.clone(),
            project.number,
            self.key.as_ref(),
            &self.endpoints,
        )
        .map_err(|failure| failure.into_error(format!("project `{}`", declared.project)))?;
        let name = self.locket.named(host.name.as_str());
        Ok((declared, client, name))
    }

    /// Returns the instance of `host` and its boot disk, `None` where the project holds none.
    async fn instance(
        &self,
        host: &Host,
    ) -> provider::Result<(super::Host, Option<(model::Instance, model::Disk)>)> {
        let (declared, client, name) = self.open(host)?;
        match client.get_instance(&declared.zone.to_string(), &name).await {
            Ok(held) => Ok((declared, Some(held))),
            Err(Failure::Absent(_)) => Ok((declared, None)),
            Err(failure) => Err(failure.into_error(format!("instance `{name}`"))),
        }
    }

    /// Returns the machine of `instance`, with what differs between it and `declared`.
    fn machine(
        &self,
        declared: &super::Host,
        (instance, disk): &(model::Instance, model::Disk),
    ) -> Machine {
        let held = InstanceState::of(instance, [disk]);
        let wanted =
            InstanceState::declared(&self.locket, &declared.project, declared, Some(&held));
        Machine {
            id: format!(
                "{}/{}",
                held.zone,
                instance.name.as_deref().unwrap_or_default()
            ),
            differences: differences(&held, &wanted)
                .iter()
                .map(ToString::to_string)
                .collect(),
        }
    }
}

#[async_trait]
impl Driver for Compute {
    fn kind(&self) -> &'static str {
        GOOGLE_CLOUD
    }

    async fn observe(&self, host: &Host) -> provider::Result<Option<Machine>> {
        let (declared, held) = self.instance(host).await?;
        Ok(held.map(|held| self.machine(&declared, &held)))
    }

    /// Makes the instance of `host` from `image`, or the snapshot its table restores, with
    /// `credential` on its volume: stages what the project does not keep, creates the instance on
    /// the locket's network at the host's address, and deletes what it staged.
    async fn create(
        &self,
        host: &Host,
        image: &Image,
        credential: &Credential<identity::Host>,
    ) -> provider::Result<Machine> {
        let (declared, client, name) = self.open(host)?;
        let failed = |failure: Failure| failure.into_error(format!("instance `{name}`"));
        let volume = volume(credential).map_err(|error| failed(unknown(&error)))?;
        let architecture = declared.architecture.to_string();
        let account = declared.store.then(|| self.locket.email(&declared.project));
        let policies: Vec<String> = (declared.snapshots.iter()).map(|_| name.clone()).collect();
        let spec = Spec {
            zone: &declared.zone.to_string(),
            machine_type: &declared.machine_type,
            architecture: &architecture,
            disk: declared.disk,
            account: account.as_deref(),
            policies: &policies,
        };
        let restore = declared.restore.as_ref().map(ToString::to_string);
        let digest;
        let boot = match &restore {
            Some(snapshot) => Boot::Snapshot(snapshot),
            None => {
                let (disk, hash) = digested(image).await.map_err(&failed)?;
                digest = hash;
                Boot::Image {
                    disk,
                    digest: &digest,
                }
            }
        };
        let made = bounded(
            CREATION,
            client.insert_instance(host.name.as_str(), &spec, boot, volume),
        )
        .await
        .map_err(failed)?;
        Ok(self.machine(&declared, &made))
    }

    /// Opens TCP to port 22 at the instance's external address.
    async fn reach(&self, host: &Host) -> provider::Result<Reach> {
        let (_, held) = self.instance(host).await?;
        let unavailable = |why: String| provider::Error::Unavailable {
            what: format!("host `{}`", host.name),
            source: why.into(),
        };
        let (instance, _) = held.ok_or_else(|| unavailable(String::from("no instance")))?;
        let address = (instance.network_interfaces.iter())
            .flat_map(|interface| &interface.access_configs)
            .find_map(|access| access.nat_ip.clone())
            .ok_or_else(|| unavailable(String::from("the instance has no external address")))?;
        let stream = tokio::net::TcpStream::connect((address.as_str(), SSH))
            .await
            .map_err(|error| provider::Error::Unavailable {
                what: format!("host `{}`", host.name),
                source: Box::new(error),
            })?;
        Ok(Box::new(stream))
    }
}

/// Returns the failure of an I/O error on this machine.
fn unknown(error: &io::Error) -> Failure {
    Failure::Unknown(identity::Report::new(error).to_string())
}

/// Returns `image`'s disk, open for reading, and the digest of its contents: the first 32 hex
/// digits of its BLAKE3 hash, which name the image the project keeps.
async fn digested(image: &Image) -> Call<(File, String)> {
    let path = image.path.clone();
    let digest = move || -> io::Result<(File, String)> {
        let mut disk = File::open(&path)?;
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(&mut disk)?;
        disk.seek(SeekFrom::Start(0))?;
        let digest = hasher.finalize().to_hex()[..32].to_owned();
        Ok((disk, digest))
    };
    tokio::task::spawn_blocking(digest)
        .await
        .map_err(|error| Failure::Unknown(error.to_string()))?
        .map_err(|error| unknown(&error))
}

/// Returns `credential` as the one file of a FAT volume labelled `locket`, in an anonymous
/// temporary file, which a host's system takes it from at its first boot.
fn volume(credential: &Credential<identity::Host>) -> io::Result<File> {
    let mut file = tempfile::tempfile()?;
    file.set_len(VOLUME)?;
    let options = fatfs::FormatVolumeOptions::new().volume_label(*VOLUME_LABEL);
    fatfs::format_volume(&mut file, options)?;
    file.seek(SeekFrom::Start(0))?;
    {
        let fat = fatfs::FileSystem::new(&mut file, fatfs::FsOptions::new())?;
        {
            let mut written = fat
                .root_dir()
                .create_file(Credential::<identity::Host>::NAME)?;
            written.truncate()?;
            written.write_all(&credential.to_bytes())?;
            written.flush()?;
        }
        fat.unmount()?;
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}
