//! The locket's network in a project: how it is created and how a held one is read.

use google_cloud_compute_v1::model::Network;
use google_cloud_gax::paginator::Paginator as _;
use serde_json::Value as Json;

use crate::http::Call;
use crate::plan::{Fields, Listed};
use crate::resource::Kind as ResourceKind;

use super::{Client, Kind, called};

/// A network's fields.
pub(super) const AUTO_SUBNETS: &str = "autoCreateSubnetworks";
pub(super) const MTU: &str = "mtu";

/// Returns the network as the plan holds it.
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
    /// Returns the locket's network, when the project holds it.
    pub(super) async fn networks(&self) -> Call<Vec<Listed>> {
        let mut pages = self
            .sdk()
            .await?
            .networks
            .list()
            .set_project(&self.project)
            .by_page();
        let mut listed = Vec::new();
        while let Some(page) = pages.next().await {
            let page = called(page)?;
            listed.extend(
                page.items
                    .into_iter()
                    .filter(|held| self.locket.owns(held.description.as_deref()))
                    .map(network),
            );
        }
        Ok(listed)
    }
}
