//! A cloud host's instance: its declaration, the image it boots, how it is created and updated,
//! and how a held one is read.

use std::fs::File;
use std::time::Duration;

use futures_util::future::LocalBoxFuture;
use google_cloud_compute_v1::model::{
    self, AccessConfig, AttachedDisk, AttachedDiskInitializeParams, Disk,
    DisksAddResourcePoliciesRequest, DisksRemoveResourcePoliciesRequest, DisksResizeRequest,
    Instance, InstancesSetMachineTypeRequest, InstancesSetServiceAccountRequest, NetworkInterface,
    ServiceAccount, ShieldedInstanceConfig, Tags,
};
use google_cloud_gax::paginator::Paginator as _;
use serde_json::Value as Json;

use crate::http::{self, Call, Failure};
use crate::kind::{Effects, Info, Step};
use crate::plan::{Fields, Listed};
use crate::resource::Kind as ResourceKind;

use super::bucket::{SCOPE, unseen_account};
use super::firewall::Port;
use super::snapshots::{Schedule, SnapshotName, path};
use super::undeclared::{Collection, Found, Object};
use super::{Client, Kind, VOLUME, Zone, called, last, region};

/// How long an instance's creation has to finish: its image built, uploaded and imported, when the
/// project holds none.
const CREATION: Duration = Duration::from_secs(2 * 60 * 60);

/// What the plan knows of a host's instance.
pub(super) const INFO: Info = Info {
    replaced_by: &[ZONE, ARCHITECTURE, SOURCE_SNAPSHOT],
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
pub(super) const RESOURCE_POLICIES: &str = "resourcePolicies";
pub(super) const SOURCE_SNAPSHOT: &str = "sourceSnapshot";

/// The status a declared instance is held in.
pub(super) const RUNNING: &str = "RUNNING";

/// The statuses of an instance on its way to [`RUNNING`], which agree with it.
pub(super) const STARTING: [&str; 3] = [RUNNING, "PROVISIONING", "STAGING"];

/// The machine series whose boot disk is Hyperdisk, which take no Persistent Disk.
pub(super) const HYPERDISK: [&str; 9] = ["c4", "c4a", "c4d", "n4", "n4a", "n4d", "m4", "x4", "h4d"];

/// A machine's architecture, as Compute names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::Display)]
pub enum Architecture {
    /// 64-bit ARM.
    #[strum(serialize = "ARM64")]
    Arm64,
    /// 64-bit x86.
    #[strum(serialize = "X86_64")]
    X86_64,
}

/// A cloud host as its project's resources derive from it: its name, the project and zone its
/// instance is in, its machine type, the size of its disk in GiB, its architecture, the ports
/// its firewall rule admits, whether it is a store host, which the project's bucket backs, its
/// disk's snapshot schedule, and the snapshot a new instance's disk is restored from.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// Its boot disk's snapshot schedule; none when it is not snapshotted.
    pub snapshots: Option<Schedule>,
    /// The snapshot its instance's boot disk is made from instead of its image; a held instance
    /// whose disk was not is replaced.
    pub restore: Option<SnapshotName>,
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

/// Returns the service account `fields` name an instance runs as, with Cloud Storage's
/// read-write scope; none when they name null.
fn service_account(fields: &Fields<Json>) -> Option<ServiceAccount> {
    let email = fields.get(SERVICE_ACCOUNT).and_then(Json::as_str)?;
    Some(ServiceAccount::new().set_email(email).set_scopes([SCOPE]))
}

impl<'a> Client<'a> {
    /// Returns each instance of the locket's, of every zone, its boot disk read from `disks`.
    pub(super) async fn instances(&self, disks: &[Disk]) -> Call<Found> {
        let sdk = self.sdk().await?;
        let mut pages = sdk
            .instances
            .aggregated_list()
            .set_project(&self.project)
            .by_page();
        let mut found = Found::default();
        while let Some(page) = pages.next().await {
            let page = called(page)?;
            let scoped = page.items.into_iter();
            let held = scoped.flat_map(|(scope, list)| {
                list.instances
                    .into_iter()
                    .map(move |held| (scope.clone(), held))
            });
            for (scope, held) in held {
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
                match self.instance_listed(held.clone(), disks) {
                    Some(listed) => found.listed.push(listed),
                    None => self.sort(object, &mut found),
                }
            }
        }
        Ok(found)
    }

    /// Returns the instance `name` in `zone` as held, with its boot disk, of its name.
    pub(super) async fn instance(&self, zone: &str, name: &str) -> Call<Listed> {
        let sdk = self.sdk().await?;
        let held = sdk
            .instances
            .get()
            .set_project(&self.project)
            .set_zone(zone)
            .set_instance(name)
            .send()
            .await;
        let disk = sdk
            .disks
            .get()
            .set_project(&self.project)
            .set_zone(zone)
            .set_disk(name)
            .send()
            .await;
        self.instance_listed(called(held)?, &[called(disk)?])
            .ok_or_else(|| Failure::Unknown(format!("instance `{name}` is not the locket's")))
    }

    /// Creates the instance of `host` with `fields`, running as the service account they name:
    /// checks its machine type's architecture,
    /// reads its address, clears a leftover staging, takes the image its host boots from the
    /// project or imports it ([`Client::boot_image`]), or the snapshot its fields name, stages
    /// its host's credential volume, creates it from both, its boot disk under the schedules its
    /// fields name, and deletes what was staged, also when the creation fails.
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
            let boot = AttachedDiskInitializeParams::new()
                .set_resource_policies(policies(region(zone), fields.get(RESOURCE_POLICIES)));
            let boot = match fields.get(SOURCE_SNAPSHOT).and_then(Json::as_str) {
                Some(snapshot) => boot.set_source_snapshot(format!("global/snapshots/{snapshot}")),
                None => boot.set_source_image(
                    self.boot_image(images, host, region(zone), architecture, disk)
                        .await?,
                ),
            };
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
                            boot.set_disk_name(name)
                                .set_description(&mark)
                                .set_disk_size_gb(size(disk))
                                .set_disk_type(&disk_type),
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
                .set_service_accounts(service_account(fields))
                .set_shielded_instance_config(
                    ShieldedInstanceConfig::new().set_enable_secure_boot(false),
                );
            let emails: Vec<String> = service_account(fields)
                .and_then(|account| account.email)
                .into_iter()
                .collect();
            http::settled(
                |failure| unseen_account(failure, &emails),
                || {
                    let insert = sdk
                        .instances
                        .insert()
                        .set_project(&self.project)
                        .set_zone(zone)
                        .set_body(body.clone());
                    self.done(insert.poller())
                },
            )
            .await
        }
        .await;
        let unstaged = self.unstage(host).await;
        created?;
        unstaged?;
        self.instance(zone, name).await
    }

    /// Sets the instance held as `held` to `fields`: grows its disk, attaches to its disk the
    /// schedules declared and not held and detaches those held and not declared, sets its
    /// machine type and its service account with it stopped and starts it, and starts it when
    /// it is not running.
    pub(super) async fn update_instance(
        &self,
        held: &Listed,
        fields: &Fields<Json>,
    ) -> Call<Listed> {
        let (zone, name) = held
            .id
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("instance `{}` has no zone", held.id)))?;
        let sdk = self.sdk().await?;
        if let Some(size) = fields.get(DISK).and_then(Json::as_i64) {
            let resize = sdk
                .disks
                .resize()
                .set_project(&self.project)
                .set_zone(zone)
                .set_disk(name)
                .set_body(DisksResizeRequest::new().set_size_gb(size));
            self.done(resize.poller()).await?;
        }
        if let Some(declared) = fields.get(RESOURCE_POLICIES) {
            let held = held.fields.get(RESOURCE_POLICIES);
            let (declared, held) = (names(Some(declared)), names(held));
            let added: Vec<&str> = declared
                .iter()
                .copied()
                .filter(|name| !held.contains(name))
                .collect();
            let removed: Vec<&str> = held
                .iter()
                .copied()
                .filter(|name| !declared.contains(name))
                .collect();
            let link = |names: &[&str]| {
                names
                    .iter()
                    .map(|policy| format!("regions/{}/resourcePolicies/{policy}", region(zone)))
                    .collect::<Vec<_>>()
            };
            if !removed.is_empty() {
                let remove = sdk
                    .disks
                    .remove_resource_policies()
                    .set_project(&self.project)
                    .set_zone(zone)
                    .set_disk(name)
                    .set_body(
                        DisksRemoveResourcePoliciesRequest::new()
                            .set_resource_policies(link(&removed)),
                    );
                self.done(remove.poller()).await?;
            }
            if !added.is_empty() {
                let add = sdk
                    .disks
                    .add_resource_policies()
                    .set_project(&self.project)
                    .set_zone(zone)
                    .set_disk(name)
                    .set_body(
                        DisksAddResourcePoliciesRequest::new().set_resource_policies(link(&added)),
                    );
                self.done(add.poller()).await?;
            }
        }
        let machine_type = fields.get(MACHINE_TYPE).and_then(Json::as_str);
        let account = fields.contains_key(SERVICE_ACCOUNT);
        if machine_type.is_some() || account {
            let stop = sdk
                .instances
                .stop()
                .set_project(&self.project)
                .set_zone(zone)
                .set_instance(name);
            self.done(stop.poller()).await?;
        }
        if account {
            let account = service_account(fields).into_iter().next();
            let emails: Vec<String> = account
                .iter()
                .filter_map(|account| account.email.clone())
                .collect();
            let body = InstancesSetServiceAccountRequest::new()
                .set_or_clear_email(account.as_ref().and_then(|account| account.email.clone()))
                .set_scopes(account.map(|account| account.scopes).unwrap_or_default());
            http::settled(
                |failure| unseen_account(failure, &emails),
                || {
                    let set = sdk
                        .instances
                        .set_service_account()
                        .set_project(&self.project)
                        .set_zone(zone)
                        .set_instance(name)
                        .set_body(body.clone());
                    self.done(set.poller())
                },
            )
            .await?;
        }
        if let Some(machine_type) = machine_type {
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
        if machine_type.is_some() || account || fields.contains_key(STATUS) {
            let start = sdk
                .instances
                .start()
                .set_project(&self.project)
                .set_zone(zone)
                .set_instance(name);
            self.done(start.poller()).await?;
        }
        self.instance(zone, name).await
    }
}

impl Client<'_> {
    /// Returns the instance as the plan holds it, when it is the locket's: its zone, machine
    /// type, boot disk's size and architecture, status, and service account, null for none;
    /// and, from its boot disk among `disks`, the schedules it is under and the snapshot it was
    /// made from.
    pub(super) fn instance_listed(&self, instance: Instance, disks: &[Disk]) -> Option<Listed> {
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
        let source = boot.and_then(|disk| disk.source.as_deref()).map(path_of);
        if let Some(disk) = disks
            .iter()
            .find(|disk| Some(path_of(disk.self_link.as_deref().unwrap_or_default())) == source)
        {
            let policies: Vec<&str> = disk
                .resource_policies
                .iter()
                .map(|policy| last(path(policy)))
                .collect();
            fields.insert(String::from(RESOURCE_POLICIES), Json::from(policies));
            let snapshot = disk.source_snapshot.as_deref().map(last);
            fields.insert(String::from(SOURCE_SNAPSHOT), Json::from(snapshot));
        }
        Some(Listed {
            id: format!("{zone}/{name}"),
            kind: ResourceKind::GoogleCloud(Kind::Instance { host }),
            fields,
        })
    }
}

/// Returns a disk's path below its project, `zones/<zone>/disks/<name>`, from a link to it.
fn path_of(link: &str) -> &str {
    link.find("zones/").map_or(link, |start| &link[start..])
}

/// Returns the names of the schedules `held`, an instance's field, names.
fn names(held: Option<&Json>) -> Vec<&str> {
    held.and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(Json::as_str)
        .collect()
}

/// Returns the links of the schedules `declared`, an instance's field, names in `region`.
fn policies(region: &str, declared: Option<&Json>) -> Vec<String> {
    names(declared)
        .into_iter()
        .map(|name| format!("regions/{region}/resourcePolicies/{name}"))
        .collect()
}
