//! A host's static external address, premium tier, in the region of its zone.

use google_cloud_compute_v1::model;
use serde::Serialize;

use super::{Found, GoogleCloud, Key, declared, google, location, marked};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::Collection;
use crate::http::{Call, Failure};

/// The external address of a host, `<locket>-<host>`, keyed `<region>/<host>`.
#[derive(Debug, Clone, Copy)]
pub struct Address;

/// An address's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressState {
    /// `EXTERNAL`.
    pub address_type: String,
    /// `PREMIUM`.
    pub network_tier: String,
    /// The IP address Compute reserved, `None` before it is.
    pub address: Option<String>,
}

impl AddressState {
    /// Returns the state of `address` as Compute holds it.
    fn of(address: &model::Address) -> AddressState {
        let name = |value: Option<&str>| value.unwrap_or_default().to_owned();
        AddressState {
            address_type: name(address.address_type.as_ref().and_then(|value| value.name())),
            network_tier: name(address.network_tier.as_ref().and_then(|value| value.name())),
            address: address.address.clone(),
        }
    }
}

/// Returns the key of the address of `host` in `region`.
pub(crate) fn key(region: &str, host: &str) -> Key {
    Key::Marked(format!("{region}/{host}"))
}

impl Kind for Address {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = AddressState;

    const NAME: &'static str = "address";
    const AFTER: &[&'static str] = &["network"];

    /// An address for each host, which carries the IP address Compute reserved once it holds one.
    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<AddressState>)>, Refused> {
        let (_, hosts) = declared(cx)?;
        Ok(hosts
            .into_iter()
            .map(|host| {
                let key = key(host.zone.region(), &host.name);
                let address = (cx.observed.get::<Address>(cx.account, &key))
                    .and_then(|held| held.state.address.clone());
                let state = AddressState {
                    address_type: String::from("EXTERNAL"),
                    network_tier: String::from("PREMIUM"),
                    address,
                };
                (key, Known::Now(state))
            })
            .collect())
    }

    fn replaces(_: &AddressState, _: &AddressState) -> bool {
        true
    }

    /// A replacement reserves another IP address.
    fn effect(_: &Key, _: &AddressState, desired: Option<&AddressState>) -> Option<&'static str> {
        desired.map(|_| "a new IP address")
    }

    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<AddressState>)]) -> Call<Listing<Self>> {
        let addresses = c.project_addresses().await?;
        c.sorted(addresses.into_iter().map(|(scope, address)| {
            let region = location(address.region.as_deref(), &scope);
            let name = address.name.clone().unwrap_or_default();
            Found {
                own: c.locket.host(&name).map(|host| format!("{region}/{host}")),
                id: format!("{region}/{name}"),
                state: AddressState::of(&address),
                location: Some(region),
                mark: marked(address.description.as_deref()),
                google: google(address.labels.keys()),
                name,
            }
        }))
    }

    async fn create(c: &Client<'_, Self>, key: &Key, _: &AddressState) -> Call<Held<Self>> {
        let Key::Marked(marked) = key else {
            unreachable!("a declared address is marked")
        };
        let (region, host) = marked
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("address `{key}` has no region")))?;
        let address = c.insert_address(region, host).await?;
        Ok(Held {
            key: key.clone(),
            id: format!("{region}/{}", c.locket.named(host)),
            state: AddressState::of(&address),
        })
    }

    async fn update(_: &Client<'_, Self>, _: &Held<Self>, _: &AddressState) -> Call<Held<Self>> {
        unreachable!("every field of an address is a new address's (`replaces`)")
    }

    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        let (region, name) = held
            .id
            .split_once('/')
            .ok_or_else(|| Failure::Refused(format!("address `{}` has no region", held.key)))?;
        c.remove(Collection::Address, Some(region), name).await
    }
}
