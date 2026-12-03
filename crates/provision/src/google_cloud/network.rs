//! The locket's network in a project: the project's networks, and the creation of the locket's.

use google_cloud_compute_v1::model::Network;
use google_cloud_gax::paginator::Paginator as _;

use crate::http::Call;

use super::{Client, called};

impl Client<'_> {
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

    /// Creates the locket's network, in auto mode with MTU 1500, marked the locket's, and returns
    /// it as the project holds it.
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
