//! A cloud host's instance: the host as its project's objects derive from it, the source of the
//! image it boots, and the project's instances, their creation and their changes.

use std::fs::File;
use std::time::Duration;

use declaration::google_cloud::{Architecture, Port, Schedule, SnapshotName, Zone};
use futures_util::future::LocalBoxFuture;
use google_cloud_compute_v1::model::{
    self, AccessConfig, AttachedDisk, AttachedDiskInitializeParams, Disk,
    DisksAddResourcePoliciesRequest, DisksRemoveResourcePoliciesRequest, DisksResizeRequest,
    Instance, InstancesSetMachineTypeRequest, InstancesSetServiceAccountRequest, NetworkInterface,
    ServiceAccount, ShieldedInstanceConfig, Tags,
};
use google_cloud_gax::paginator::Paginator as _;

use crate::http::{self, Call, Failure};

use super::storage::SCOPE;
use super::unseen_account;
use super::{Client, VOLUME, called, region};

/// How long an instance's creation has to finish: its image built, uploaded and imported, when the
/// project holds none.
pub(super) const CREATION: Duration = Duration::from_secs(2 * 60 * 60);

/// The status a declared instance is held in.
pub(super) const RUNNING: &str = "RUNNING";

/// The statuses of an instance on its way to [`RUNNING`], which agree with it.
pub(super) const STARTING: [&str; 3] = [RUNNING, "PROVISIONING", "STAGING"];

/// The machine series whose boot disk is Hyperdisk, which take no Persistent Disk.
pub(super) const HYPERDISK: [&str; 9] = ["c4", "c4a", "c4d", "n4", "n4a", "n4d", "m4", "x4", "h4d"];

/// A cloud host as its project's objects derive from it: its name, the project and zone its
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

    /// Notes that the project of `host`, whose instance a plan creates, keeps no image it boots:
    /// the creation imports the image, its disk built here ([`Images::disk`]).
    fn imports(&self, host: &str);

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
    /// The snapshot schedules its boot disk is under, by name.
    pub(super) policies: &'a [String],
    /// The snapshot its boot disk is made from, instead of its image.
    pub(super) snapshot: Option<&'a str>,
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
    /// The snapshot schedules attached to its boot disk, by name.
    pub(super) attach: Vec<&'a str>,
    /// The snapshot schedules detached from its boot disk, by name.
    pub(super) detach: Vec<&'a str>,
    /// Whether the instance is started when neither of the above stopped it.
    pub(super) start: bool,
}

/// Returns the service account `email`, with Cloud Storage's read-write scope.
fn account(email: &str) -> ServiceAccount {
    ServiceAccount::new().set_email(email).set_scopes([SCOPE])
}

/// Returns the links of the snapshot schedules `names` in `region`.
fn policies<'a>(region: &str, names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    (names.into_iter())
        .map(|name| format!("regions/{region}/resourcePolicies/{name}"))
        .collect()
}

impl Client<'_> {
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

    /// Returns the instance `name` in `zone` as the project holds it, with its boot disk, of its
    /// name.
    pub(super) async fn get_instance(&self, zone: &str, name: &str) -> Call<(Instance, Disk)> {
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
        Ok((called(held)?, called(disk)?))
    }

    /// Creates the instance of `host` as `spec`: checks its machine type's architecture,
    /// reads its address, clears a leftover staging, takes the image its host boots from the
    /// project or imports it ([`Client::boot_image`]), or the snapshot `spec` names, stages its
    /// host's credential volume, creates it from both, its boot disk under the schedules `spec`
    /// names, and deletes what was staged, also when the creation fails. Returns it as the
    /// project holds it.
    pub(super) async fn insert_instance(
        &self,
        host: &str,
        spec: &Spec<'_>,
    ) -> Call<(Instance, Disk)> {
        let name = &self.locket.named(host);
        let Spec {
            zone,
            machine_type,
            architecture,
            disk,
            account: email,
            policies: schedules,
            snapshot,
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
            let boot = AttachedDiskInitializeParams::new().set_resource_policies(policies(
                region(zone),
                schedules.iter().map(String::as_str),
            ));
            let boot = match snapshot {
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
                .set_service_accounts(email.map(account))
                .set_shielded_instance_config(
                    ShieldedInstanceConfig::new().set_enable_secure_boot(false),
                );
            let emails: Vec<String> = email.map(str::to_owned).into_iter().collect();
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
        self.get_instance(zone, name).await
    }

    /// Applies `edit` to the instance `name` in `zone`: grows its disk, detaches and attaches
    /// its disk's schedules, sets its machine type and its service account with it stopped and
    /// starts it, and starts it when `edit` says it is not running. Returns it as the project
    /// holds it.
    pub(super) async fn modify_instance(
        &self,
        zone: &str,
        name: &str,
        edit: &Edit<'_>,
    ) -> Call<(Instance, Disk)> {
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
        if !edit.detach.is_empty() {
            let detach = sdk
                .disks
                .remove_resource_policies()
                .set_project(&self.project)
                .set_zone(zone)
                .set_disk(name)
                .set_body(
                    DisksRemoveResourcePoliciesRequest::new()
                        .set_resource_policies(policies(region(zone), edit.detach.iter().copied())),
                );
            self.done(detach.poller()).await?;
        }
        if !edit.attach.is_empty() {
            let attach = sdk
                .disks
                .add_resource_policies()
                .set_project(&self.project)
                .set_zone(zone)
                .set_disk(name)
                .set_body(
                    DisksAddResourcePoliciesRequest::new()
                        .set_resource_policies(policies(region(zone), edit.attach.iter().copied())),
                );
            self.done(attach.poller()).await?;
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
            let body = InstancesSetServiceAccountRequest::new()
                .set_or_clear_email(account.as_ref().and_then(|account| account.email.clone()))
                .set_scopes(account.map(|account| account.scopes).unwrap_or_default());
            let emails: Vec<String> = email.map(str::to_owned).into_iter().collect();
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
