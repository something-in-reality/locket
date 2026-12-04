//! The collections of a project the locket deletes from, and the deletion of an object of each.

use google_cloud_compute_v1::model::Disk;
use google_cloud_gax::paginator::Paginator as _;

use crate::http::{Call, Failure, Refusal};

use super::{Client, called};

/// A collection of a project's objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "snake_case")]
pub(super) enum Collection {
    /// VPC networks.
    Network,
    /// Subnets of a network.
    Subnetwork,
    /// Static addresses.
    Address,
    /// Firewall rules.
    Firewall,
    /// VM instances.
    Instance,
    /// Disks.
    Disk,
    /// Images.
    Image,
    /// Snapshot schedules, resource policies.
    ResourcePolicy,
}

impl Client {
    /// Returns each disk of the project, of every zone, with the scope that holds it, as the
    /// current observe read it.
    pub(super) async fn read_disks(&self) -> Call<Vec<(String, Disk)>> {
        let read = self.read();
        let disks = read.disks.get_or_try_init(|| self.project_disks());
        Ok(disks.await?.clone())
    }

    /// Returns each disk of the project, of every zone, with the scope that holds it.
    pub(super) async fn project_disks(&self) -> Call<Vec<(String, Disk)>> {
        let sdk = self.sdk().await?;
        let mut pages = sdk
            .disks
            .aggregated_list()
            .set_project(&self.project)
            .by_page();
        let mut disks = Vec::new();
        while let Some(page) = pages.next().await {
            for (scope, list) in called(page)?.items {
                disks.extend(list.disks.into_iter().map(|held| (scope.clone(), held)));
            }
        }
        Ok(disks)
    }

    /// Deletes the object of `collection` whose id is `id`: `<location>/<name>`, its region or
    /// zone, or `<name>` of a global object.
    pub(super) async fn remove(&self, collection: Collection, id: &str) -> Call<()> {
        let (location, name) = id
            .split_once('/')
            .map_or((None, id), |(at, name)| (Some(at), name));
        let sdk = self.sdk().await?;
        let project = &self.project;
        let located = || {
            location.ok_or_else(|| {
                Failure::Refused(Refusal::Unlocated {
                    kind: collection.to_string(),
                    key: name.to_owned(),
                })
            })
        };
        match collection {
            Collection::Network => {
                let delete = sdk.networks.delete().set_project(project).set_network(name);
                self.done(delete.poller()).await
            }
            Collection::Subnetwork => {
                let delete = sdk
                    .subnetworks
                    .delete()
                    .set_project(project)
                    .set_region(located()?)
                    .set_subnetwork(name);
                self.done(delete.poller()).await
            }
            Collection::Address => {
                let delete = sdk
                    .addresses
                    .delete()
                    .set_project(project)
                    .set_region(located()?)
                    .set_address(name);
                self.done(delete.poller()).await
            }
            Collection::Firewall => {
                let delete = sdk
                    .firewalls
                    .delete()
                    .set_project(project)
                    .set_firewall(name);
                self.done(delete.poller()).await
            }
            Collection::Instance => {
                let delete = sdk
                    .instances
                    .delete()
                    .set_project(project)
                    .set_zone(located()?)
                    .set_instance(name);
                self.done(delete.poller()).await
            }
            Collection::Disk => {
                let delete = sdk
                    .disks
                    .delete()
                    .set_project(project)
                    .set_zone(located()?)
                    .set_disk(name);
                self.done(delete.poller()).await
            }
            Collection::Image => {
                let delete = sdk.images.delete().set_project(project).set_image(name);
                self.done(delete.poller()).await
            }
            Collection::ResourcePolicy => {
                let delete = sdk
                    .resource_policies
                    .delete()
                    .set_project(project)
                    .set_region(located()?)
                    .set_resource_policy(name);
                self.done(delete.poller()).await
            }
        }
    }
}
