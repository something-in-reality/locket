//! [`Relay`]: the preset of every endpoint of a cluster, a host's and a `belmont` process's alike:
//! the relay it homes on, how it finds its peers and what it publishes of itself; and
//! [`Relay::host`], which binds a host's endpoint on the hosts' UDP port.

use std::net::Ipv4Addr;

use futures_util::StreamExt as _;
use futures_util::stream::{self, BoxStream};
use identity::{EndpointId, RelayUrl};
use iroh::address_lookup::{self, AddressLookup, EndpointInfo, Item};
use iroh::endpoint::presets::{self, Preset};
use iroh::endpoint::{BindError, Builder};
use iroh::{Endpoint, EndpointAddr, RelayMode};
use tracing::warn;

/// The UDP port a host's endpoint binds, which belmont's NixOS module opens in the host's
/// firewall. IANA assigns it to no service, and it is below the ports Linux and macOS give a
/// socket that names none.
const PORT: u16 = 23566;

/// A cluster's relay, as the [`Preset`] of each of its endpoints.
///
/// A cluster that declares no relay runs on iroh's [`presets::N0`]: n0's relays, and n0's lookup
/// of each endpoint's home relay.
///
/// A cluster that declares a relay gives every endpoint that relay alone, so each endpoint's home
/// relay is known: an endpoint's address is its id and the relay's URL, and the preset resolves
/// every id to it with no lookup service, and publishes nothing. Through the relay two endpoints
/// exchange their addresses and move to a direct path, as with n0's.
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

impl Relay {
    /// The UDP port a host's endpoint binds, which a cloud host's firewall rule admits.
    pub const PORT: u16 = PORT;

    /// Binds a host's endpoint: this preset's builder as `configure` completes it, on UDP port
    /// 23566, which the host's firewall accepts, so a peer's first packet reaches it. While another
    /// socket holds the port, the endpoint binds a port of the system's choosing and the host
    /// says so: its peers then reach it through the relay first.
    ///
    /// # Errors
    ///
    /// The endpoint failing to bind on either port.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use iroh::SecretKey;
    /// use protocol::Relay;
    ///
    /// # async fn bind(key: SecretKey) -> Result<(), Box<dyn std::error::Error>> {
    /// let endpoint = Relay::default()
    ///     .host(|builder| builder.secret_key(key.clone()))
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn host(
        &self,
        configure: impl Fn(Builder) -> Builder,
    ) -> Result<Endpoint, BindError> {
        let builder = || configure(Endpoint::builder(self.clone()));
        let fixed = builder()
            .bind_addr((Ipv4Addr::UNSPECIFIED, PORT))
            .expect("the unspecified address is a bind address");
        match fixed.bind().await {
            Ok(endpoint) => Ok(endpoint),
            Err(error) => {
                warn!(%error, port = PORT, "failed to bind the host's port; binding another");
                builder().bind().await
            }
        }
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

#[cfg(test)]
mod tests {
    use std::net::UdpSocket;

    use super::*;

    // A host's endpoint binds the hosts' port, unless a socket of this machine holds it already;
    // a second host of the machine binds another port.
    #[tokio::test]
    async fn a_host_binds_the_port_and_a_second_host_another() {
        let free = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT)).is_ok();
        let relay = Relay::from(Some("https://relay.invalid".parse().expect("a relay URL")));
        let port = |endpoint: &Endpoint| {
            let sockets = endpoint.bound_sockets();
            let v4 = sockets.iter().find(|socket| socket.is_ipv4());
            v4.expect("an IPv4 socket").port()
        };
        let first = relay.host(|builder| builder).await.expect("a host");
        assert_eq!(port(&first) == PORT, free);
        let second = relay.host(|builder| builder).await.expect("a second host");
        assert_ne!(port(&second), PORT);
        first.close().await;
        second.close().await;
    }
}
