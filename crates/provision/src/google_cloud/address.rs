//! A host's static external address: the project's addresses, and the reservation of a host's.

use google_cloud_compute_v1::model::{self, Address};
use google_cloud_gax::paginator::Paginator as _;

use crate::http::Call;

use super::{Client, called};

impl Client<'_> {
    /// Returns each address of the project, of every region, with the scope that holds it.
    pub(super) async fn project_addresses(&self) -> Call<Vec<(String, Address)>> {
        let sdk = self.sdk().await?;
        let mut pages = sdk
            .addresses
            .aggregated_list()
            .set_project(&self.project)
            .by_page();
        let mut addresses = Vec::new();
        while let Some(page) = pages.next().await {
            for (scope, list) in called(page)?.items {
                addresses.extend(list.addresses.into_iter().map(|held| (scope.clone(), held)));
            }
        }
        Ok(addresses)
    }

    /// Reserves the external address of `host` in `region`, premium and marked the locket's, and
    /// returns it as the project holds it.
    pub(super) async fn insert_address(&self, region: &str, host: &str) -> Call<Address> {
        let sdk = self.sdk().await?;
        let (project, name) = (&self.project, &self.locket.named(host));
        let body = Address::new()
            .set_name(name)
            .set_description(self.locket.mark())
            .set_address_type(model::address::AddressType::External)
            .set_network_tier(model::address::NetworkTier::Premium);
        let insert = sdk
            .addresses
            .insert()
            .set_project(project)
            .set_region(region)
            .set_body(body);
        self.done(insert.poller()).await?;
        let held = sdk
            .addresses
            .get()
            .set_project(project)
            .set_region(region)
            .set_address(name);
        called(held.send().await)
    }
}
