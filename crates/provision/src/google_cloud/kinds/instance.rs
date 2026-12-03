//! A host's instance: its machine, boot disk and credential volume, on the locket's network and
//! the host's address.
//!
//! Creation stages the host's disks ([`Client::insert_instance`]): the image its host boots,
//! imported when the project keeps none, and its credential volume, deleted once the instance
//! is made.

use std::collections::BTreeSet;

use google_cloud_compute_v1::model;
use serde::Serialize;

use super::{Found, GoogleCloud, Key, declared, google, location, marked};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::Collection;
use crate::google_cloud::instance::{CREATION, Edit, RUNNING, STARTING, Spec};
use crate::google_cloud::last;
use crate::http::{Call, Failure};
use declaration::google_cloud::Architecture;

/// The instance of a host, `<locket>-<host>`.
#[derive(Debug, Clone, Copy)]
pub struct Instance;

/// An instance's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceState {
    /// Its zone.
    pub zone: String,
    /// Its machine type, as `c4a-standard-4`.
    pub machine_type: String,
    /// Its boot disk's size in GiB; 0 where Compute gives none.
    pub disk_gb: u64,
    /// Its boot disk's architecture; `None` where Compute gives none a host builds for.
    pub architecture: Option<Architecture>,
    /// `RUNNING`, where Compute holds it running or on its way to running, and otherwise
    /// Compute's status.
    pub status: String,
    /// The service account it runs as, `None` for none.
    pub service_account: Option<String>,
}

impl InstanceState {
    /// Returns the state of `instance` as Compute holds it.
    fn of(instance: &model::Instance) -> InstanceState {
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
        }
    }
}

/// Returns `instance`, of the host `key` names, as held.
fn held(key: &Key, instance: &model::Instance) -> Held<Instance> {
    let state = InstanceState::of(instance);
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
    const AFTER: &[&'static str] = &["network", "address", "firewall", "service_account"];
    const LIMIT: std::time::Duration = CREATION;

    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<InstanceState>)>, Refused> {
        let (locket, hosts) = declared(cx)?;
        let email = locket.email(cx.account);
        Ok(hosts
            .into_iter()
            .map(|host| {
                let state = InstanceState {
                    zone: host.zone.to_string(),
                    machine_type: host.machine_type.clone(),
                    disk_gb: host.disk,
                    architecture: Some(host.architecture),
                    status: RUNNING.to_owned(),
                    service_account: host.store.then(|| email.clone()),
                };
                (Key::Marked(host.name.clone()), Known::Now(state))
            })
            .collect())
    }

    /// Another zone, another architecture, or a smaller disk needs a new instance.
    fn replaces(held: &InstanceState, desired: &InstanceState) -> bool {
        held.zone != desired.zone
            || held.architecture != desired.architecture
            || desired.disk_gb < held.disk_gb
    }

    /// Lists the instances, and fails each declared instance the project does not hold whose
    /// image the project keeps none of and this machine cannot give, so nothing is made in the
    /// project ([`BootImage::unavailable`](crate::BootImage::unavailable)).
    async fn list(
        c: &Client<'_, Self>,
        declared: &[(Key, Known<InstanceState>)],
    ) -> Call<Listing<Self>> {
        let instances = c.project_instances().await?;
        let mut listing = c.sorted(instances.into_iter().map(|(scope, instance)| {
            let zone = location(instance.zone.as_deref(), &scope);
            let name = instance.name.clone().unwrap_or_default();
            let grouped = instance.metadata.as_ref().is_some_and(|metadata| {
                (metadata.items.iter()).any(|item| item.key.as_deref() == Some("created-by"))
            });
            Found {
                own: c.locket.host(&name).map(str::to_owned),
                id: format!("{zone}/{name}"),
                state: InstanceState::of(&instance),
                location: Some(zone),
                mark: marked(instance.description.as_deref()),
                google: grouped || google(instance.labels.keys()),
                name,
            }
        }))?;
        if let Some(images) = c.images {
            let kept: BTreeSet<String> = (c.project_images().await?.into_iter())
                .filter(|image| c.locket.owns(image.description.as_deref()))
                .filter_map(|image| image.name)
                .collect();
            for (key, _) in declared {
                if listing.held.iter().any(|held| held.key == *key) {
                    continue;
                }
                let host = key.host();
                match images.image(host).await {
                    Ok(image) => match image.unavailable {
                        Some(why) if !kept.contains(&c.locket.kept(&image.digest)) => {
                            let refused = format!(
                                "cannot give the image of host `{host}`: project `{}` keeps no \
                                 `{}` of locket `{}`, and {why}",
                                c.project,
                                c.locket.kept(&image.digest),
                                c.locket.name
                            );
                            listing
                                .failed
                                .push((key.clone(), Failure::Refused(refused)));
                        }
                        _ => {}
                    },
                    Err(failure) => listing.failed.push((key.clone(), failure)),
                }
            }
        }
        Ok(listing)
    }

    /// A deletion or a replacement deletes the instance's disks; a machine type or a service
    /// account is set with the instance stopped; a larger disk grows its pool at the next boot.
    fn effect(
        _: &Key,
        held: &InstanceState,
        desired: Option<&InstanceState>,
    ) -> Option<&'static str> {
        match desired {
            None => Some("deletes its disks"),
            Some(desired) if Self::replaces(held, desired) => Some("deletes its disks"),
            Some(desired)
                if held.machine_type != desired.machine_type
                    || held.service_account != desired.service_account =>
            {
                Some("stops and starts the instance")
            }
            Some(desired) if held.disk_gb != desired.disk_gb => {
                Some("grows its pool at the next boot")
            }
            Some(_) => None,
        }
    }

    async fn create(c: &Client<'_, Self>, key: &Key, desired: &InstanceState) -> Call<Held<Self>> {
        let architecture = desired
            .architecture
            .map(|architecture| architecture.to_string());
        let spec = Spec {
            zone: &desired.zone,
            machine_type: &desired.machine_type,
            architecture: architecture.as_deref().unwrap_or_default(),
            disk: desired.disk_gb,
            account: desired.service_account.as_deref(),
        };
        Ok(held(key, &c.insert_instance(key.host(), &spec).await?))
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
        };
        let instance = c.modify_instance(zone, name, &edit).await?;
        Ok(held(&held_.key, &instance))
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        let (zone, name) = held
            .id
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("instance `{}` has no zone", held.key)))?;
        c.remove(Collection::Instance, Some(zone), name).await
    }
}
