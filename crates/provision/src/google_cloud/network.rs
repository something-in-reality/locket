//! The locket's network in a project: how it is created and how a held one is read.

use google_cloud_compute_v1::model::Network;
use google_cloud_gax::paginator::Paginator as _;
use serde_json::Value as Json;
use std::collections::HashMap;

use crate::http::Call;
use crate::kind::{Effects, Info, Step};
use crate::plan::{Fields, Listed};
use crate::resource::Kind as ResourceKind;

use super::undeclared::{Collection, Found, Object};
use super::{Client, Kind, called, last};

/// A network's fields.
pub(super) const AUTO_SUBNETS: &str = "autoCreateSubnetworks";
pub(super) const MTU: &str = "mtu";

/// Returns the network as the plan holds it.
/// What the plan knows of the locket's network.
pub(super) const INFO: Info = Info {
    replaced_by: &[AUTO_SUBNETS, MTU],
    effects: Effects {
        remove: "deleting its images",
        ..Effects::PLAIN
    },
    ..Info::new(Step::Network)
};

pub(super) fn network(network: Network) -> Listed {
    Listed {
        kind: ResourceKind::GoogleCloud(Kind::Network),
        id: network.name.clone().unwrap_or_default(),
        fields: Fields::from([
            (
                String::from(AUTO_SUBNETS),
                Json::from(network.auto_create_subnetworks.unwrap_or_default()),
            ),
            (String::from(MTU), Json::from(network.mtu.unwrap_or(1460))),
        ]),
    }
}

impl<'a> Client<'a> {
    /// Returns each network of the project.
    pub(super) async fn project_networks(&self) -> Call<Vec<Network>> {
        let mut pages = self
            .sdk()
            .await?
            .networks
            .list()
            .set_project(&self.project)
            .by_page();
        let mut networks = Vec::new();
        while let Some(page) = pages.next().await {
            networks.extend(called(page)?.items);
        }
        Ok(networks)
    }

    /// Returns the locket's network, when the project holds it, and each other network with,
    /// for an undeclared custom-mode one, its subnets.
    pub(super) async fn networks(&self) -> Call<Found> {
        let mut found = Found::default();
        for held in self.project_networks().await? {
            if self.locket.owns(held.description.as_deref()) {
                found.listed.push(network(held));
                continue;
            }
            let object = Object::new(
                Collection::Network,
                None,
                held.name.as_deref(),
                held.description.as_deref(),
                &HashMap::new(),
            );
            if object.mark.is_none() && held.auto_create_subnetworks == Some(false) {
                for subnet in &held.subnetworks {
                    let region = subnet
                        .split("/regions/")
                        .nth(1)
                        .and_then(|rest| rest.split('/').next());
                    let subnet = Object::new(
                        Collection::Subnetwork,
                        region,
                        Some(last(subnet)),
                        None,
                        &HashMap::new(),
                    );
                    self.sort(subnet, &mut found);
                }
            }
            self.sort(object, &mut found);
        }
        Ok(found)
    }
}

impl Client<'_> {
    /// Creates the locket's network, in auto mode with Compute's default MTU, and returns it as
    /// held.
    pub(super) async fn create_network(&self) -> Call<Listed> {
        Ok(network(self.insert_network().await?))
    }

    /// Creates the locket's network, and returns it as the project holds it.
    pub(super) async fn insert_network(&self) -> Call<Network> {
        let sdk = self.sdk().await?;
        let (project, name) = (&self.project, &self.locket.name);
        let body = Network::new()
            .set_name(name)
            .set_description(self.locket.mark())
            .set_auto_create_subnetworks(true)
            .set_mtu(1500);
        let insert = sdk.networks.insert().set_project(project).set_body(body);
        self.done(insert.poller()).await?;
        let held = sdk.networks.get().set_project(project).set_network(name);
        called(held.send().await)
    }
}
