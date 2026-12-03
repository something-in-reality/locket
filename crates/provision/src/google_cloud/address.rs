//! A host's static external address: how it is created and how a held one is read.

use google_cloud_compute_v1::model::{self, Address};
use google_cloud_gax::paginator::Paginator as _;
use serde_json::Value as Json;

use crate::http::{Call, Failure};
use crate::kind::{Effects, Info, Step};
use crate::plan::{Fields, Listed};
use crate::resource::Kind as ResourceKind;

use super::undeclared::{Collection, Found, Object};
use super::{Client, Kind, called, last};

/// An address's fields.
/// What the plan knows of a host's address.
pub(super) const INFO: Info = Info {
    replaced_by: &[ADDRESS_TYPE, NETWORK_TIER],
    effects: Effects {
        update: None,
        replace: "replace with a new IP address",
        remove: "",
    },
    ..Info::new(Step::Address)
};

pub(super) const ADDRESS_TYPE: &str = "addressType";
pub(super) const NETWORK_TIER: &str = "networkTier";

impl<'a> Client<'a> {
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

    /// Returns each address of the locket's, of every region.
    pub(super) async fn addresses(&self) -> Call<Found> {
        let mut found = Found::default();
        for (scope, held) in self.project_addresses().await? {
            let object = Object::new(
                Collection::Address,
                Some(held.region.as_deref().unwrap_or(&scope)),
                held.name.as_deref(),
                held.description.as_deref(),
                &held.labels,
            );
            match self.address(held.clone()) {
                Some(listed) => found.listed.push(listed),
                None => self.sort(object, &mut found),
            }
        }
        Ok(found)
    }
}

impl Client<'_> {
    /// Returns the address as the plan holds it, when it is the locket's, with its IP address.
    pub(super) fn address(&self, address: Address) -> Option<Listed> {
        let host = self.owned(address.name.as_deref(), address.description.as_deref())?;
        let name = address.name.unwrap_or_default();
        let region = last(address.region.as_deref().unwrap_or_default()).to_owned();
        let name_of = |value: Option<&str>| Json::from(value.unwrap_or_default());
        Some(Listed {
            id: format!("{region}/{name}"),
            kind: ResourceKind::GoogleCloud(Kind::Address { region, host }),
            fields: Fields::from([
                (
                    String::from(ADDRESS_TYPE),
                    name_of(address.address_type.as_ref().and_then(|value| value.name())),
                ),
                (
                    String::from(NETWORK_TIER),
                    name_of(address.network_tier.as_ref().and_then(|value| value.name())),
                ),
                (String::from("address"), name_of(address.address.as_deref())),
            ]),
        })
    }
}

impl Client<'_> {
    /// Reserves the external address of `host` in `region`, and returns it as held.
    pub(super) async fn create_address(&self, region: &str, host: &str) -> Call<Listed> {
        let name = self.locket.named(host);
        self.address(self.insert_address(region, host).await?)
            .ok_or_else(|| Failure::Unknown(format!("address `{name}` is not the locket's")))
    }

    /// Reserves the external address of `host` in `region`, and returns it as the project holds
    /// it.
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
