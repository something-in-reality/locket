//! [`Relay`], the relay preset of every endpoint of a locket.

use std::net::Ipv4Addr;

use futures_util::StreamExt as _;
use futures_util::stream::{self, BoxStream};
use identity::{EndpointId, RelayUrl};
use iroh::address_lookup::{self, AddressLookup, EndpointInfo, Item};
use iroh::endpoint::Builder;
use iroh::endpoint::presets::{self, Preset};
use iroh::{Endpoint, EndpointAddr, RelayMode};

use crate::error::{Error, Result};

/// A locket's relay, as the [`Preset`] of each of its endpoints, a host's and a `locket`
/// process's alike.
///
/// Every endpoint's TLS is [`identity::tls::quic_provider`]'s. Without a declared relay the
/// locket runs on iroh's [`presets::N0`]: n0's relays and address lookup. With one, every endpoint
/// homes on that relay alone, so an endpoint's address is its id and the relay's URL: the preset
/// resolves every id without a lookup service and publishes nothing. Endpoints still move to a
/// direct path through the relay, as with n0's.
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
    /// Returns the preset of a locket that declares `relay`, if any.
    fn from(relay: Option<RelayUrl>) -> Self {
        Relay(relay)
    }
}

impl Relay {
    /// The UDP port a host's endpoint binds on IPv4, which the host's firewall opens.
    ///
    /// It lets a peer behind an address-dependent NAT reach a host with a public address
    /// directly, once the relay has told the peer the address. IANA assigns it to no service, and
    /// it is below the ephemeral port ranges of Linux and macOS.
    pub const PORT: u16 = 23566;

    /// Binds a host's endpoint on UDP port [`Relay::PORT`], with this preset's builder as
    /// `configure` completes it.
    ///
    /// # Errors
    ///
    /// [`Error::Bind`] if the endpoint cannot bind, as while another socket holds the port.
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
    pub async fn host(&self, configure: impl FnOnce(Builder) -> Builder) -> Result<Endpoint> {
        let builder = configure(Endpoint::builder(self.clone()))
            .bind_addr((Ipv4Addr::UNSPECIFIED, Relay::PORT))
            .expect("the unspecified address is a bind address");
        let bound = builder.bind().await;
        bound.map_err(|source| Error::Bind {
            port: Relay::PORT,
            source,
        })
    }
}

impl Preset for Relay {
    /// Applies the relay and its address lookup, and [`identity::tls::quic_provider`] to every
    /// TLS connection of the endpoint: QUIC's and the relay's.
    fn apply(self, builder: Builder) -> Builder {
        let builder = match self.0 {
            None => presets::N0.apply(builder),
            Some(relay) => presets::Minimal
                .apply(builder)
                .relay_mode(RelayMode::custom([relay.clone()]))
                .address_lookup(RelayLookup(relay)),
        };
        builder.crypto_provider(identity::tls::quic_provider())
    }
}

/// The address lookup of a locket with one relay: every endpoint's home relay is that relay.
#[derive(Debug)]
struct RelayLookup(RelayUrl);

impl AddressLookup for RelayLookup {
    /// Resolves `endpoint` to its id at the locket's relay.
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

    // A host's endpoint binds the port, and fails naming it while another socket holds it. If
    // another program on this machine holds the port, only the refusal is checked.
    #[tokio::test]
    async fn a_host_binds_the_port_and_fails_to_while_another_socket_holds_it() {
        let relay = Relay::from(Some("https://relay.invalid".parse().expect("a relay URL")));
        let taken = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, Relay::PORT));
        let refused = relay
            .host(|builder| builder)
            .await
            .expect_err("the port taken");
        assert!(
            matches!(
                refused,
                Error::Bind {
                    port: Relay::PORT,
                    ..
                }
            ),
            "{refused}"
        );
        let Ok(taken) = taken else {
            return;
        };
        drop(taken);
        let host = relay.host(|builder| builder).await.expect("a host");
        let sockets = host.bound_sockets();
        let v4 = sockets.iter().find(|socket| socket.is_ipv4());
        assert_eq!(v4.expect("an IPv4 socket").port(), Relay::PORT);
        host.close().await;
    }
}
