//! A host's instance: its machine, boot disk and credential volume, on the locket's network and
//! the host's address.
//!
//! The driver of kind `google-cloud` makes an instance ([`Compute`](crate::Compute)); this kind
//! holds a made one to its host's table, sets in place what Compute sets in place, deletes one
//! to replace it, which the driver makes again, and deletes the instance of a host the locket no
//! longer has.

use google_cloud_compute_v1::model;
use serde::Serialize;

use super::{Found, GoogleCloud, Key, declared, google, location, marked};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::instance::{Edit, Host, RUNNING, STARTING};
use crate::google_cloud::snapshots::path;
use crate::google_cloud::table::Architecture;
use crate::google_cloud::{Collection, Locket, last};
use crate::http::{Call, Failure};

/// The instance of a host, `<locket>-<host>`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Instance;

/// An instance's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstanceState {
    /// Its zone.
    pub(crate) zone: String,
    /// Its machine type, as `c4a-standard-4`.
    pub(crate) machine_type: String,
    /// Its boot disk's size in GiB; 0 where Compute gives none.
    pub(crate) disk_gb: u64,
    /// Its boot disk's architecture; `None` where Compute gives none a host builds for.
    pub(crate) architecture: Option<Architecture>,
    /// `RUNNING`, where Compute holds it running or on its way to running, and otherwise
    /// Compute's status.
    pub(crate) status: String,
    /// The service account it runs as, `None` for none.
    pub(crate) service_account: Option<String>,
    /// The snapshot schedules its boot disk is under, by name.
    pub(crate) resource_policies: Vec<String>,
    /// The snapshot its boot disk was made from; `None` for an image.
    pub(crate) source_snapshot: Option<String>,
}

impl InstanceState {
    /// Returns the state the instance of `host` of `locket` is declared in, `held` where the
    /// project holds it: running, as the locket's bucket's service account `email` where the
    /// host is a store host, its disk made from the snapshot it names or else as it was made.
    pub(crate) fn declared(
        locket: &Locket,
        project: &str,
        host: &Host,
        held: Option<&InstanceState>,
    ) -> Self {
        let source_snapshot = match &host.restore {
            Some(snapshot) => Some(snapshot.to_string()),
            None => held.and_then(|held| held.source_snapshot.clone()),
        };
        InstanceState {
            zone: host.zone.to_string(),
            machine_type: host.machine_type.clone(),
            disk_gb: host.disk,
            architecture: Some(host.architecture),
            status: RUNNING.to_owned(),
            service_account: host.store.then(|| locket.email(project)),
            resource_policies: (host.snapshots.iter())
                .map(|_| locket.named(&host.name))
                .collect(),
            source_snapshot,
        }
    }

    /// Returns the state of `instance` as Compute holds it, with its boot disk among `disks`.
    pub(crate) fn of<'a>(
        instance: &model::Instance,
        disks: impl IntoIterator<Item = &'a model::Disk>,
    ) -> Self {
        let boot = instance.disks.iter().find(|disk| disk.boot == Some(true));
        let status = instance
            .status
            .as_ref()
            .and_then(|status| status.name())
            .unwrap_or_default();
        InstanceState {
            zone: last(instance.zone.as_deref().unwrap_or_default()).to_owned(),
            machine_type: last(instance.machine_type.as_deref().unwrap_or_default()).to_owned(),
            disk_gb: boot
                .and_then(|disk| disk.disk_size_gb)
                .and_then(|size| u64::try_from(size).ok())
                .unwrap_or_default(),
            architecture: boot
                .and_then(|disk| disk.architecture.as_ref())
                .and_then(|architecture| architecture.name())
                .and_then(|name| name.parse().ok()),
            status: if STARTING.contains(&status) {
                RUNNING.to_owned()
            } else {
                status.to_owned()
            },
            service_account: instance
                .service_accounts
                .first()
                .and_then(|account| account.email.clone()),
            resource_policies: Vec::new(),
            source_snapshot: None,
        }
        .with_disk(boot.and_then(|boot| {
            let source = disk_path(boot.source.as_deref()?);
            (disks.into_iter())
                .find(|disk| disk_path(disk.self_link.as_deref().unwrap_or_default()) == source)
        }))
    }

    /// Returns the state with what `disk`, its boot disk, holds: the schedules it is under and
    /// the snapshot it was made from.
    fn with_disk(self, disk: Option<&model::Disk>) -> Self {
        let Some(disk) = disk else { return self };
        InstanceState {
            resource_policies: (disk.resource_policies.iter())
                .map(|policy| last(path(policy)).to_owned())
                .collect(),
            source_snapshot: disk
                .source_snapshot
                .as_deref()
                .map(|link| last(link).to_owned()),
            ..self
        }
    }
}

/// Returns a disk's path below its project, `zones/<zone>/disks/<name>`, from a link to it.
fn disk_path(link: &str) -> &str {
    link.find("zones/").map_or(link, |start| &link[start..])
}

/// Returns `instance`, of the host `key` names, with its boot disk `disk`, as held.
fn held(key: &Key, (instance, disk): &(model::Instance, model::Disk)) -> Held<Instance> {
    let state = InstanceState::of(instance, [disk]);
    Held {
        key: key.clone(),
        id: format!(
            "{}/{}",
            state.zone,
            instance.name.as_deref().unwrap_or_default()
        ),
        state,
    }
}

impl Kind for Instance {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = InstanceState;

    const NAME: &'static str = "instance";
    const AFTER: &[&'static str] = &[
        "network",
        "address",
        "firewall",
        "service_account",
        "snapshots",
    ];
    const RECREATES: bool = false;

    /// The instance of each host of the project the project holds, as its host's table states
    /// it; an instance it does not hold is the driver's to make.
    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<InstanceState>)>, Refused> {
        let (locket, hosts) = declared(cx)?;
        Ok(hosts
            .into_iter()
            .filter_map(|host| {
                let key = Key::Marked(host.name.clone());
                let held = cx.observed.get::<Instance>(cx.account, &key)?;
                let state = InstanceState::declared(locket, cx.account, host, Some(&held.state));
                Some((key, Known::Now(state)))
            })
            .collect())
    }

    /// Another zone, another architecture, a smaller disk, or a disk not made from the snapshot
    /// the host names needs a new instance.
    fn replaces(held: &InstanceState, desired: &InstanceState) -> bool {
        held.zone != desired.zone
            || held.architecture != desired.architecture
            || desired.disk_gb < held.disk_gb
            || held.source_snapshot != desired.source_snapshot
    }

    /// Lists the instances, each with its boot disk.
    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<InstanceState>)]) -> Call<Listing<Self>> {
        let (instances, disks) = futures_util::try_join!(c.project_instances(), c.read_disks())?;
        let disks: Vec<&model::Disk> = disks.iter().map(|(_, disk)| disk).collect();
        c.sorted(instances.into_iter().map(|(scope, instance)| {
            let zone = location(instance.zone.as_deref(), &scope);
            let name = instance.name.clone().unwrap_or_default();
            let grouped = instance.metadata.as_ref().is_some_and(|metadata| {
                (metadata.items.iter()).any(|item| item.key.as_deref() == Some("created-by"))
            });
            Found {
                own: c.locket.host(&name).map(str::to_owned),
                state: InstanceState::of(&instance, disks.iter().copied()),
                location: Some(zone),
                mark: marked(instance.description.as_deref()),
                google: grouped || google(instance.labels.keys()),
                name,
            }
        }))
    }

    /// A deletion or a replacement deletes the instance's disks; a machine type or a service
    /// account is set with the instance stopped; a larger disk grows its pool at the next boot;
    /// a schedule is attached or detached in place.
    fn effect(
        _: &Key,
        held: &InstanceState,
        desired: Option<&InstanceState>,
    ) -> Option<&'static str> {
        match desired {
            None => Some("deletes its disks"),
            Some(desired) if Self::replaces(held, desired) => {
                Some("deletes its disks; the driver makes it again")
            }
            Some(desired)
                if held.machine_type != desired.machine_type
                    || held.service_account != desired.service_account =>
            {
                Some("stops and starts the instance")
            }
            Some(desired) if held.disk_gb != desired.disk_gb => {
                Some("grows its pool at the next boot")
            }
            Some(desired) if held.resource_policies != desired.resource_policies => {
                Some("sets its disk's snapshot schedule in place")
            }
            Some(_) => None,
        }
    }

    /// Grows the disk in place, sets the machine type and the service account with the instance
    /// stopped, and starts it where it stopped or is not running.
    async fn update(
        c: &Client<'_, Self>,
        held_: &Held<Self>,
        desired: &InstanceState,
    ) -> Call<Held<Self>> {
        let (zone, name) = held_
            .id
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("instance `{}` has no zone", held_.key)))?;
        let was = &held_.state;
        let edit = Edit {
            disk: (was.disk_gb != desired.disk_gb)
                .then(|| i64::try_from(desired.disk_gb).unwrap_or(i64::MAX)),
            machine_type: (was.machine_type != desired.machine_type)
                .then_some(desired.machine_type.as_str()),
            account: (was.service_account != desired.service_account)
                .then_some(desired.service_account.as_deref()),
            start: was.status != desired.status,
            attach: (desired.resource_policies.iter())
                .filter(|policy| !was.resource_policies.contains(policy))
                .map(String::as_str)
                .collect(),
            detach: (was.resource_policies.iter())
                .filter(|policy| !desired.resource_policies.contains(policy))
                .map(String::as_str)
                .collect(),
        };
        let instance = c.modify_instance(zone, name, &edit).await?;
        Ok(held(&held_.key, &instance))
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        c.remove(Collection::Instance, &held.id).await
    }
}
