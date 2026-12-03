//! The locket's network: one per project that holds a host, in auto mode with MTU 1500.

use google_cloud_compute_v1::model;
use serde::Serialize;

use super::{Found, GoogleCloud, Key, declared, marked};
use crate::engine::{Client, Context, Held, Kind, Known, Listing, Refused};
use crate::google_cloud::Collection;
use crate::http::Call;

/// The locket's network, `<locket>`.
#[derive(Debug, Clone, Copy)]
pub struct Network;

/// A network's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkState {
    /// Whether Compute makes a subnet in each region.
    pub auto_create_subnetworks: bool,
    /// The largest packet in bytes.
    pub mtu: i32,
}

impl NetworkState {
    /// Returns the state of `network` as Compute holds it, whose MTU is 1460 unless set.
    fn of(network: &model::Network) -> NetworkState {
        NetworkState {
            auto_create_subnetworks: network.auto_create_subnetworks.unwrap_or_default(),
            mtu: network.mtu.unwrap_or(1460),
        }
    }
}

/// Returns `network` as held.
fn held(network: &model::Network) -> Held<Network> {
    let name = network.name.clone().unwrap_or_default();
    Held {
        key: Key::Marked(name.clone()),
        id: name,
        state: NetworkState::of(network),
    }
}

impl Kind for Network {
    type Provider = GoogleCloud;
    type Key = Key;
    type State = NetworkState;

    const NAME: &'static str = "network";

    fn desired(cx: &Context<'_, GoogleCloud>) -> Result<Vec<(Key, Known<NetworkState>)>, Refused> {
        let (locket, hosts) = declared(cx)?;
        let state = NetworkState {
            auto_create_subnetworks: true,
            mtu: 1500,
        };
        Ok(hosts
            .first()
            .map(|_| (Key::Marked(locket.name.clone()), Known::Now(state)))
            .into_iter()
            .collect())
    }

    /// Every field is a new network's.
    fn replaces(_: &NetworkState, _: &NetworkState) -> bool {
        true
    }

    /// A deletion or a replacement of the locket's network deletes the images the locket keeps.
    fn effect(key: &Key, _: &NetworkState, _: Option<&NetworkState>) -> Option<&'static str> {
        matches!(key, Key::Marked(_)).then_some("deletes its images")
    }

    async fn list(c: &Client<'_, Self>, _: &[(Key, Known<NetworkState>)]) -> Call<Listing<Self>> {
        let networks = c.project_networks().await?;
        c.sorted(networks.into_iter().map(|network| {
            let name = network.name.clone().unwrap_or_default();
            Found {
                own: Some(name.clone()),
                id: name.clone(),
                state: NetworkState::of(&network),
                location: None,
                mark: marked(network.description.as_deref()),
                google: false,
                name,
            }
        }))
    }

    async fn create(c: &Client<'_, Self>, _: &Key, _: &NetworkState) -> Call<Held<Self>> {
        Ok(held(&c.insert_network().await?))
    }

    async fn update(_: &Client<'_, Self>, _: &Held<Self>, _: &NetworkState) -> Call<Held<Self>> {
        unreachable!("every field of a network is a new network's (`replaces`)")
    }

    /// Deletes the network and, when it is the locket's, the images the locket keeps.
    async fn delete(c: &Client<'_, Self>, held: &Held<Self>) -> Call<()> {
        c.remove(Collection::Network, None, &held.id).await?;
        match held.key {
            Key::Marked(_) => c.delete_cached().await,
            Key::Unmarked { .. } => Ok(()),
        }
    }
}
