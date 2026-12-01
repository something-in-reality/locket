//! [`Relay`]: the preset of every endpoint of a cluster, a host's and a `belmont` process's alike:
//! the relay it homes on and how it finds its peers; and [`Relay::host`], which binds a host's
//! endpoint on the hosts' UDP port, [`Relay::PORT`].

use std::net::Ipv4Addr;

use futures_util::StreamExt as _;
use futures_util::stream::{self, BoxStream};
use identity::{EndpointId, RelayUrl};
use iroh::address_lookup::{self, AddressLookup, EndpointInfo, Item};
use iroh::endpoint::Builder;
use iroh::endpoint::presets::{self, Preset};
use iroh::{Endpoint, EndpointAddr, RelayMode};

use crate::error::{Error, Result};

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
    /// The UDP port a host's endpoint binds on IPv4, which the host's firewall opens. Open, it
    /// lets a peer behind an address-dependent NAT reach a host with a public address directly,
    /// once the relay has told the peer the host's address; nothing publishes the address. IANA
    /// assigns the port to no service, and it is below the ports Linux and macOS give a socket
    /// that names none.
    pub const PORT: u16 = 23566;

    /// Binds a host's endpoint: this preset's builder as `configure` completes it, on UDP port
    /// [`Relay::PORT`].
    ///
    /// # Errors
    ///
    /// [`Error::Bind`] when the endpoint fails to bind, as while another socket holds the port.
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

    // A host's endpoint binds the hosts' port, and fails to bind, naming the port, while another
    // socket holds it. Where another program of this machine holds the port, as a host's own
    // process does, the refusal alone is held to.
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
        assert!(refused.to_string().contains("`23566`"), "{refused}");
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
