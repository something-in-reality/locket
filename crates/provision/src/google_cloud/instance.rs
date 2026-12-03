//! A cloud host's instance: its declaration, the image it boots, how it is created and updated,
//! and how a held one is read.

use std::fs::File;
use std::time::Duration;

use futures_util::future::LocalBoxFuture;
use google_cloud_compute_v1::model::{
    self, AccessConfig, AttachedDisk, AttachedDiskInitializeParams, DisksResizeRequest, Instance,
    InstancesSetMachineTypeRequest, InstancesSetServiceAccountRequest, NetworkInterface,
    ServiceAccount, ShieldedInstanceConfig, Tags,
};
use google_cloud_gax::paginator::Paginator as _;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::http::{Call, Failure};
use crate::kind::{Effects, Info, Step};
use crate::plan::{Fields, Listed};
use crate::resource::Kind as ResourceKind;

use super::bucket::SCOPE;
use super::firewall::Port;
use super::undeclared::{Collection, Found, Object};
use super::{Client, Kind, VOLUME, Zone, called, last, region};

/// How long an instance's creation has to finish: its image built, uploaded and imported, when the
/// project holds none.
pub(super) const CREATION: Duration = Duration::from_secs(2 * 60 * 60);

/// What the plan knows of a host's instance.
pub(super) const INFO: Info = Info {
    replaced_by: &[ZONE, ARCHITECTURE],
    effects: Effects {
        update: Some(
            "restart for a machine type or a service account, grow at next boot for a disk",
        ),
        replace: "replace, deleting its disks",
        remove: "deleting its disks",
    },
    limit: CREATION,
    ..Info::new(Step::Instance)
};

/// An instance's fields.
pub(super) const ZONE: &str = "zone";
pub(super) const MACHINE_TYPE: &str = "machineType";
pub(super) const DISK: &str = "diskSizeGb";
pub(super) const ARCHITECTURE: &str = "architecture";
pub(super) const STATUS: &str = "status";
pub(super) const SERVICE_ACCOUNT: &str = "serviceAccount";

/// The status a declared instance is held in.
pub(super) const RUNNING: &str = "RUNNING";

/// The statuses of an instance on its way to [`RUNNING`], which agree with it.
pub(super) const STARTING: [&str; 3] = [RUNNING, "PROVISIONING", "STAGING"];

/// The machine series whose boot disk is Hyperdisk, which take no Persistent Disk.
pub(super) const HYPERDISK: [&str; 9] = ["c4", "c4a", "c4d", "n4", "n4a", "n4d", "m4", "x4", "h4d"];

/// A machine's architecture, as Compute names it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::Display, Serialize, Deserialize,
)]
pub enum Architecture {
    /// 64-bit ARM.
    #[strum(serialize = "ARM64")]
    #[serde(rename = "ARM64")]
    Arm64,
    /// 64-bit x86.
    #[strum(serialize = "X86_64")]
    #[serde(rename = "X86_64")]
    X86_64,
}

impl Architecture {
    /// Returns the architecture Compute names `name`, when it is one locket builds for.
    pub(super) fn named(name: &str) -> Option<Architecture> {
        match name {
            "ARM64" => Some(Architecture::Arm64),
            "X86_64" => Some(Architecture::X86_64),
            _ => None,
        }
    }
}

/// A cloud host as its project's resources derive from it: its name, the project and zone its
/// instance is in, its machine type, the size of its disk in GiB, its architecture, the ports
/// its firewall rule admits, and whether it is a store host, which the project's bucket backs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// The host's name.
    pub name: String,
    /// Its project: an account of `accounts/google-cloud/`.
    pub project: String,
    /// Its instance's zone.
    pub zone: Zone,
    /// Its instance's machine type, as `c4a-standard-4`.
    pub machine_type: String,
    /// Its boot disk's size, in GiB.
    pub disk: u64,
    /// Its system's architecture.
    pub architecture: Architecture,
    /// What its firewall rule admits from anywhere.
    pub ports: Vec<Port>,
    /// Whether it holds the locket's store, backed by the project's bucket, and so runs as the
    /// bucket's service account.
    pub store: bool,
}

impl Host {
    /// Returns the host's external address, in its zone's region.
    pub(crate) fn address(&self) -> Kind {
        Kind::Address {
            region: self.zone.region().to_owned(),
            host: self.name.clone(),
        }
    }
}

/// The image a new instance of a host boots, as [`Images::image`] evaluates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootImage {
    /// The digest of the image's store path, which names it in the project.
    pub digest: String,
    /// Why this machine cannot give the image's disk, with the remedy; `None` when it can.
    pub unavailable: Option<String>,
}

/// The source of each cloud host's disks: the image its instance boots, which carries no
/// credential, and the volume that carries its credential.
///
/// Each fails as the change that needs the disk fails: unknown when the source may answer on a
/// later try, refused otherwise.
pub trait Images {
    /// Evaluates the image a new instance of the host `host` boots.
    fn image<'a>(&'a self, host: &'a str) -> LocalBoxFuture<'a, Result<BootImage, Failure>>;

    /// Returns the disk of that image, built: a raw GPT disk, open for reading.
    fn disk<'a>(&'a self, host: &'a str) -> LocalBoxFuture<'a, Result<File, Failure>>;

    /// Returns the host's credential as a FAT volume labelled `locket`, open for reading, which
    /// nothing else holds.
    fn volume<'a>(&'a self, host: &'a str) -> LocalBoxFuture<'a, Result<File, Failure>>;
}

/// Returns the disk type of a disk of `machine_type`, with the smallest size in GiB it takes:
/// Hyperdisk Balanced, 4 GiB, for a series of [`HYPERDISK`], and otherwise balanced Persistent
/// Disk, 10 GiB.
pub(super) fn disk_type(machine_type: &str) -> (&'static str, u64) {
    let series = machine_type.split('-').next().unwrap_or_default();
    if HYPERDISK.contains(&series) {
        ("hyperdisk-balanced", 4)
    } else {
        ("pd-balanced", 10)
    }
}

/// What an instance is made as.
pub(super) struct Spec<'a> {
    pub(super) zone: &'a str,
    pub(super) machine_type: &'a str,
    pub(super) architecture: &'a str,
    /// The boot disk's size in GiB.
    pub(super) disk: u64,
    /// The service account the instance runs as, none for no account.
    pub(super) account: Option<&'a str>,
}

/// What is set of a held instance.
#[derive(Default)]
pub(super) struct Edit<'a> {
    /// The boot disk's size in GiB, grown in place.
    pub(super) disk: Option<i64>,
    /// The machine type, set with the instance stopped.
    pub(super) machine_type: Option<&'a str>,
    /// The service account, set with the instance stopped; `Some(None)` removes it.
    pub(super) account: Option<Option<&'a str>>,
    /// Whether the instance is started when neither of the above stopped it.
    pub(super) start: bool,
}

/// Returns the service account `email`, with Cloud Storage's read-write scope.
fn account(email: &str) -> ServiceAccount {
    ServiceAccount::new().set_email(email).set_scopes([SCOPE])
}

impl<'a> Client<'a> {
    /// Returns each instance of the project, of every zone, with the scope that holds it.
    pub(super) async fn project_instances(&self) -> Call<Vec<(String, Instance)>> {
        let sdk = self.sdk().await?;
        let mut pages = sdk
            .instances
            .aggregated_list()
            .set_project(&self.project)
            .by_page();
        let mut instances = Vec::new();
        while let Some(page) = pages.next().await {
            for (scope, list) in called(page)?.items {
                instances.extend(list.instances.into_iter().map(|held| (scope.clone(), held)));
            }
        }
        Ok(instances)
    }

    /// Returns each instance of the locket's, of every zone.
    pub(super) async fn instances(&self) -> Call<Found> {
        let mut found = Found::default();
        for (scope, held) in self.project_instances().await? {
            let grouped = held.metadata.as_ref().is_some_and(|metadata| {
                (metadata.items.iter()).any(|item| item.key.as_deref() == Some("created-by"))
            });
            let object = Object::new(
                Collection::Instance,
                Some(held.zone.as_deref().unwrap_or(&scope)),
                held.name.as_deref(),
                held.description.as_deref(),
                &held.labels,
            )
            .google(grouped);
            match self.instance_listed(held.clone()) {
                Some(listed) => found.listed.push(listed),
                None => self.sort(object, &mut found),
            }
        }
        Ok(found)
    }

    /// Returns the instance `name` in `zone` as the project holds it.
    pub(super) async fn get_instance(&self, zone: &str, name: &str) -> Call<Instance> {
        let held = self
            .sdk()
            .await?
            .instances
            .get()
            .set_project(&self.project)
            .set_zone(zone)
            .set_instance(name)
            .send()
            .await;
        called(held)
    }

    /// Creates the instance of `host` with `fields`, running as the service account they name,
    /// as [`Client::insert_instance`] does.
    pub(super) async fn create_instance(&self, host: &str, fields: &Fields<Json>) -> Call<Listed> {
        let name = &self.locket.named(host);
        let text = |field: &str| {
            fields
                .get(field)
                .and_then(Json::as_str)
                .ok_or_else(|| Failure::Refused(format!("`{field}` of instance `{name}` missing")))
        };
        let (zone, machine_type, architecture) =
            (text(ZONE)?, text(MACHINE_TYPE)?, text(ARCHITECTURE)?);
        let disk = fields
            .get(DISK)
            .and_then(Json::as_u64)
            .ok_or_else(|| Failure::Refused(format!("`{DISK}` of instance `{name}` missing")))?;
        let spec = Spec {
            zone,
            machine_type,
            architecture,
            disk,
            account: fields.get(SERVICE_ACCOUNT).and_then(Json::as_str),
        };
        let held = self.insert_instance(host, &spec).await?;
        self.instance_listed(held)
            .ok_or_else(|| Failure::Unknown(format!("instance `{name}` is not the locket's")))
    }

    /// Creates the instance of `host` as `spec`: checks its machine type's architecture,
    /// reads its address, clears a leftover staging, takes the image its host boots from the
    /// project or imports it ([`Client::boot_image`]), stages its host's credential volume,
    /// creates it from both, and deletes what was staged, also when the creation fails. Returns
    /// it as the project holds it.
    pub(super) async fn insert_instance(&self, host: &str, spec: &Spec<'_>) -> Call<Instance> {
        let name = &self.locket.named(host);
        let Spec {
            zone,
            machine_type,
            architecture,
            disk,
            account: email,
        } = *spec;
        let sdk = self.sdk().await?;
        let held = sdk
            .machine_types
            .get()
            .set_project(&self.project)
            .set_zone(zone)
            .set_machine_type(machine_type)
            .send()
            .await;
        if let Some(held) = called(held)?
            .architecture
            .and_then(|held| held.name().map(str::to_owned))
            && held != architecture
        {
            return Err(Failure::Refused(format!(
                "machine type `{machine_type}` is {held}, not {architecture} of host `{host}`"
            )));
        }
        let ip = sdk
            .addresses
            .get()
            .set_project(&self.project)
            .set_region(region(zone))
            .set_address(name)
            .send()
            .await;
        let ip = called(ip)?
            .address
            .ok_or_else(|| Failure::Unknown(format!("address `{name}` holds no IP address")))?;
        self.unstage(host).await?;
        let created = async {
            let images = self
                .images
                .ok_or_else(|| Failure::Refused(format!("no image of host `{host}` is given")))?;
            let boot = self
                .boot_image(images, host, region(zone), architecture, disk)
                .await?;
            let volume = images.volume(host).await?;
            let (disk_type, smallest) = disk_type(machine_type);
            let volume = self
                .stage(name, host, region(zone), volume, None, smallest)
                .await?;
            let mark = self.locket.mark();
            let disk_type = format!("zones/{zone}/diskTypes/{disk_type}");
            let size = |gib: u64| i64::try_from(gib).unwrap_or(i64::MAX);
            let body = Instance::new()
                .set_name(name)
                .set_description(&mark)
                .set_machine_type(format!("zones/{zone}/machineTypes/{machine_type}"))
                .set_disks([
                    AttachedDisk::new()
                        .set_boot(true)
                        .set_auto_delete(true)
                        .set_initialize_params(
                            AttachedDiskInitializeParams::new()
                                .set_disk_name(name)
                                .set_description(&mark)
                                .set_disk_size_gb(size(disk))
                                .set_disk_type(&disk_type)
                                .set_source_image(boot),
                        ),
                    AttachedDisk::new()
                        .set_auto_delete(true)
                        .set_device_name(VOLUME)
                        .set_initialize_params(
                            AttachedDiskInitializeParams::new()
                                .set_disk_name(self.locket.volume(host))
                                .set_description(&mark)
                                .set_disk_size_gb(size(smallest))
                                .set_disk_type(&disk_type)
                                .set_source_image(volume),
                        ),
                ])
                .set_network_interfaces([NetworkInterface::new()
                    .set_network(format!("global/networks/{}", self.locket.name))
                    .set_nic_type(model::network_interface::NicType::Gvnic)
                    .set_access_configs([AccessConfig::new()
                        .set_name("external")
                        .set_type(model::access_config::Type::OneToOneNat)
                        .set_nat_ip(ip)
                        .set_network_tier(model::access_config::NetworkTier::Premium)])])
                .set_tags(Tags::new().set_items([name]))
                .set_service_accounts(email.map(account))
                .set_shielded_instance_config(
                    ShieldedInstanceConfig::new().set_enable_secure_boot(false),
                );
            let insert = sdk
                .instances
                .insert()
                .set_project(&self.project)
                .set_zone(zone)
                .set_body(body);
            self.done(insert.poller()).await
        }
        .await;
        let unstaged = self.unstage(host).await;
        created?;
        unstaged?;
        self.get_instance(zone, name).await
    }

    /// Sets the instance held as `held` to `fields`, as [`Client::modify_instance`] does.
    pub(super) async fn update_instance(
        &self,
        held: &Listed,
        fields: &Fields<Json>,
    ) -> Call<Listed> {
        let (zone, name) = held
            .id
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("instance `{}` has no zone", held.id)))?;
        let edit = Edit {
            disk: fields.get(DISK).and_then(Json::as_i64),
            machine_type: fields.get(MACHINE_TYPE).and_then(Json::as_str),
            account: fields
                .contains_key(SERVICE_ACCOUNT)
                .then(|| fields.get(SERVICE_ACCOUNT).and_then(Json::as_str)),
            start: fields.contains_key(STATUS),
        };
        let held = self.modify_instance(zone, name, &edit).await?;
        self.instance_listed(held)
            .ok_or_else(|| Failure::Unknown(format!("instance `{name}` is not the locket's")))
    }

    /// Applies `edit` to the instance `name` in `zone`: grows its disk, sets its machine type and
    /// its service account with it stopped and starts it, and starts it when `edit` says it is
    /// not running. Returns it as the project holds it.
    pub(super) async fn modify_instance(
        &self,
        zone: &str,
        name: &str,
        edit: &Edit<'_>,
    ) -> Call<Instance> {
        let sdk = self.sdk().await?;
        if let Some(size) = edit.disk {
            let resize = sdk
                .disks
                .resize()
                .set_project(&self.project)
                .set_zone(zone)
                .set_disk(name)
                .set_body(DisksResizeRequest::new().set_size_gb(size));
            self.done(resize.poller()).await?;
        }
        let stopped = edit.machine_type.is_some() || edit.account.is_some();
        if stopped {
            let stop = sdk
                .instances
                .stop()
                .set_project(&self.project)
                .set_zone(zone)
                .set_instance(name);
            self.done(stop.poller()).await?;
        }
        if let Some(email) = edit.account {
            let account = email.map(account);
            let set = sdk
                .instances
                .set_service_account()
                .set_project(&self.project)
                .set_zone(zone)
                .set_instance(name)
                .set_body(
                    InstancesSetServiceAccountRequest::new()
                        .set_or_clear_email(
                            account.as_ref().and_then(|account| account.email.clone()),
                        )
                        .set_scopes(account.map(|account| account.scopes).unwrap_or_default()),
                );
            self.done(set.poller()).await?;
        }
        if let Some(machine_type) = edit.machine_type {
            let set = sdk
                .instances
                .set_machine_type()
                .set_project(&self.project)
                .set_zone(zone)
                .set_instance(name)
                .set_body(
                    InstancesSetMachineTypeRequest::new()
                        .set_machine_type(format!("zones/{zone}/machineTypes/{machine_type}")),
                );
            self.done(set.poller()).await?;
        }
        if stopped || edit.start {
            let start = sdk
                .instances
                .start()
                .set_project(&self.project)
                .set_zone(zone)
                .set_instance(name);
            self.done(start.poller()).await?;
        }
        self.get_instance(zone, name).await
    }
}

impl Client<'_> {
    /// Returns the instance as the plan holds it, when it is the locket's: its zone, machine
    /// type, boot disk's size and architecture, status, and service account, null for none.
    pub(super) fn instance_listed(&self, instance: Instance) -> Option<Listed> {
        let host = self.owned(instance.name.as_deref(), instance.description.as_deref())?;
        let name = instance.name.unwrap_or_default();
        let zone = last(instance.zone.as_deref().unwrap_or_default()).to_owned();
        let boot = instance.disks.iter().find(|disk| disk.boot == Some(true));
        let mut fields = Fields::from([
            (String::from(ZONE), Json::from(zone.clone())),
            (
                String::from(MACHINE_TYPE),
                Json::from(last(instance.machine_type.as_deref().unwrap_or_default())),
            ),
            (
                String::from(STATUS),
                Json::from(
                    instance
                        .status
                        .as_ref()
                        .and_then(|status| status.name())
                        .unwrap_or_default(),
                ),
            ),
        ]);
        let account = instance.service_accounts.first();
        let account = account.and_then(|account| account.email.clone());
        fields.insert(String::from(SERVICE_ACCOUNT), Json::from(account));
        if let Some(size) = boot.and_then(|disk| disk.disk_size_gb) {
            fields.insert(String::from(DISK), Json::from(size));
        }
        if let Some(architecture) = boot
            .and_then(|disk| disk.architecture.as_ref())
            .and_then(|architecture| architecture.name())
        {
            fields.insert(String::from(ARCHITECTURE), Json::from(architecture));
        }
        Some(Listed {
            id: format!("{zone}/{name}"),
            kind: ResourceKind::GoogleCloud(Kind::Instance { host }),
            fields,
        })
    }
}
