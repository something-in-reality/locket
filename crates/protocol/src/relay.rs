//! [`Relay`]: the preset of every endpoint of a cluster, a host's and a `belmont` process's alike:
//! the relay it homes on and how it finds its peers.

use futures_util::StreamExt as _;
use futures_util::stream::{self, BoxStream};
use identity::{EndpointId, RelayUrl};
use iroh::address_lookup::{self, AddressLookup, EndpointInfo, Item};
use iroh::endpoint::Builder;
use iroh::endpoint::presets::{self, Preset};
use iroh::{EndpointAddr, RelayMode};

/// A cluster's relay, as the [`Preset`] of each of its endpoints.
///
/// A cluster that declares no relay runs on iroh's [`presets::N0`]: n0's relays, and n0's lookup
/// of each endpoint's home relay. A cluster that declares one gives every endpoint that relay
/// alone, so each endpoint's home relay is known: an endpoint's address is its id and the relay's
/// URL, and the preset resolves every id to it with no lookup service. Through the relay two
/// endpoints exchange their addresses and move to a direct path, as with n0's.
///
/// # Examples
///
/// ```no_run
/// use iroh::Endpoint;
/// use protocol::Relay;
///
/// # async fn bind() -> Result<(), Box<dyn std::error::Error>> {
/// let relay = Relay::from(Some("https://relay.example.org".parse()?));
/// let endpoint = Endpoint::builder(relay).bind().await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Relay(Option<RelayUrl>);

impl From<Option<RelayUrl>> for Relay {
    /// Returns the preset of a cluster that declares `relay`, or none.
    fn from(relay: Option<RelayUrl>) -> Self {
        Relay(relay)
    }
}

impl Preset for Relay {
    fn apply(self, builder: Builder) -> Builder {
        match self.0 {
            None => presets::N0.apply(builder),
            Some(relay) => presets::Minimal
                .apply(builder)
                .relay_mode(RelayMode::custom([relay.clone()]))
                .address_lookup(RelayLookup(relay)),
        }
    }
}

/// The address lookup of a cluster with one relay: every endpoint's home relay is that relay.
#[derive(Debug)]
struct RelayLookup(RelayUrl);

impl AddressLookup for RelayLookup {
    /// Resolves `endpoint` to its id at the cluster's relay.
    fn resolve(
        &self,
        endpoint: EndpointId,
    ) -> Option<BoxStream<'static, Result<Item, address_lookup::Error>>> {
        let address = EndpointAddr::new(endpoint).with_relay_url(self.0.clone());
        let item = Item::new(EndpointInfo::from(address), "relay_lookup", None);
        Some(stream::iter([Ok(item)]).boxed())
    }
}
