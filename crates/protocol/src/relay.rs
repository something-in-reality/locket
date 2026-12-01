//! [`Relay`]: the preset of every endpoint of a cluster, a host's and a `belmont` process's alike:
//! the relay it homes on, how it finds its peers and what it publishes of itself; and
//! [`Relay::host`], which binds a host's endpoint on the hosts' UDP port.

use std::borrow::Cow;
use std::net::{Ipv4Addr, SocketAddr};

use futures_util::StreamExt as _;
use futures_util::stream::{self, BoxStream};
use identity::{EndpointId, RelayUrl};
use iroh::address_lookup::{
    self, AddrFilter, AddressLookup, DnsAddressLookup, EndpointInfo, Item, PkarrPublisher,
    PkarrResolver,
};
use iroh::endpoint::presets::{self, Preset};
use iroh::endpoint::{BindError, Builder, default_relay_mode};
use iroh::{Endpoint, EndpointAddr, RelayMode, TransportAddr};
use tracing::warn;

/// The UDP port a host's endpoint binds, which belmont's NixOS module opens in the host's
/// firewall. IANA assigns it to no service, and it is below the ports Linux and macOS give a
/// socket that names none.
const PORT: u16 = 23566;

/// The most private addresses an endpoint publishes.
const PUBLISHED: usize = 8;

/// A cluster's relay, as the [`Preset`] of each of its endpoints.
///
/// A cluster that declares no relay runs on n0's relays and n0's lookup, as iroh's
/// [`presets::N0`] does, and each endpoint publishes, beside its home relay, its private IPv4
/// addresses, eight at most. A dial sends its first packets to every address the lookup returns,
/// so a peer on the endpoint's network or machine opens the connection with no relay. A record of
/// one relay and eight such addresses is within what the lookup's server takes, whatever they
/// are.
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
            None => presets::Minimal
                .apply(builder)
                .relay_mode(default_relay_mode())
                .address_lookup(PkarrPublisher::n0_dns().addr_filter(published()))
                .address_lookup(PkarrResolver::n0_dns())
                .address_lookup(DnsAddressLookup::n0_dns()),
            Some(relay) => presets::Minimal
                .apply(builder)
                .relay_mode(RelayMode::custom([relay.clone()]))
                .address_lookup(RelayLookup(relay)),
        }
    }
}

/// Returns the filter of what an endpoint publishes of its addresses: its first relay, and its
/// first [`PUBLISHED`] private IPv4 addresses.
fn published() -> AddrFilter {
    AddrFilter::new(|addrs| {
        let relay = addrs.iter().filter(|addr| addr.is_relay()).take(1);
        let private = addrs.iter().filter(|addr| is_private(addr)).take(PUBLISHED);
        Cow::Owned(relay.chain(private).cloned().collect())
    })
}

/// Returns whether `addr` is an IPv4 address of a private network (RFC 1918).
fn is_private(addr: &TransportAddr) -> bool {
    matches!(addr, TransportAddr::Ip(SocketAddr::V4(addr)) if addr.ip().is_private())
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
    use std::time::Duration;

    use iroh::SecretKey;
    use iroh::tls::CaTlsConfig;

    use super::*;

    /// How long a check waits for what it expects.
    const WAIT: Duration = Duration::from_secs(20);

    /// The ALPN of the test's protocol.
    const ECHO: &[u8] = b"belmont-test/echo/0";

    fn ip(text: &str) -> TransportAddr {
        TransportAddr::Ip(text.parse().expect("a socket address"))
    }

    fn relay(text: &str) -> TransportAddr {
        TransportAddr::Relay(text.parse().expect("a relay URL"))
    }

    // An endpoint publishes its first relay and its private IPv4 addresses, in their order, eight
    // at most: no public, loopback, link-local, shared or IPv6 address.
    #[test]
    fn published_is_one_relay_and_the_private_ipv4_addresses() {
        let home = relay("https://usw1-1.relay.n0.iroh.link./");
        let mut addrs = vec![
            ip("203.0.113.7:23566"),
            ip("192.168.64.43:23566"),
            home.clone(),
            ip("127.0.0.1:23566"),
            ip("169.254.10.1:23566"),
            ip("[fd00::1]:23566"),
            ip("[2001:db8::1]:23566"),
            relay("https://second.example.org/"),
            ip("172.16.0.9:23566"),
            ip("100.64.0.1:23566"),
        ];
        let private = [
            ip("192.168.64.43:23566"),
            ip("172.16.0.9:23566"),
            ip("10.0.0.1:23566"),
            ip("10.0.0.2:23566"),
            ip("10.0.0.3:23566"),
            ip("10.0.0.4:23566"),
            ip("10.0.0.5:23566"),
            ip("10.0.0.6:23566"),
        ];
        addrs.extend(private[2..].iter().cloned());
        addrs.extend([ip("10.0.0.7:23566"), ip("10.0.0.8:23566")]);

        let published = published().apply(&addrs).into_owned();
        let expected: Vec<_> = std::iter::once(home).chain(private).collect();
        assert_eq!(published, expected);
    }

    // What an endpoint publishes of any addresses encodes as a record of the lookup: the longest
    // relay URL a TXT string holds, and eight private addresses at their longest. The same
    // addresses unfiltered are past the record's size.
    #[test]
    fn a_published_record_is_within_the_lookups_size() {
        let key = SecretKey::from_bytes(&[7; 32]);
        let record = |addrs: &Vec<TransportAddr>| {
            let address = EndpointAddr::from_parts(key.public(), addrs.iter().cloned());
            EndpointInfo::from(address).to_pkarr_signed_packet(&key, 30)
        };
        let longest = format!("https://relay.example.org/{}", "a".repeat(223));
        assert_eq!(format!("relay={longest}").len(), 255);
        let mut addrs = vec![relay(&longest)];
        for third in 0..=255 {
            addrs.push(ip(&format!("192.168.{third}.255:65535")));
            addrs.push(ip(&format!("[2001:db8::{third:x}]:65535")));
        }
        assert!(
            record(&addrs).is_err(),
            "expected the unfiltered record refused"
        );

        let published = published().apply(&addrs).into_owned();
        assert_eq!(published.len(), 1 + PUBLISHED);
        record(&published).expect("the published record");
    }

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

    // A dial by id alone reaches an endpoint through the private address it publishes, with the
    // relay of both unreachable: the lookup returns the address, and the connection's paths are
    // direct.
    #[tokio::test]
    #[ignore = "needs a private IPv4 address, which the build sandbox lacks"]
    async fn a_dial_reaches_a_published_address_with_no_relay() {
        let (_, url, server) = iroh::test_utils::run_relay_server()
            .await
            .expect("a relay server");
        drop(server);
        let lookup = iroh::test_utils::DnsPkarrServer::run()
            .await
            .expect("a lookup server");
        let endpoint = || {
            let publisher = PkarrPublisher::builder(lookup.pkarr_url().clone());
            Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::custom([url.clone()]))
                .ca_tls_config(CaTlsConfig::insecure_skip_verify())
                .address_lookup(publisher.addr_filter(published()))
                .address_lookup(DnsAddressLookup::builder("dns.iroh.test".to_owned()))
                .dns_resolver(lookup.dns_resolver())
                .alpns(vec![ECHO.to_vec()])
                .bind()
        };
        let dialer = endpoint().await.expect("a dialer");
        let host = endpoint().await.expect("a host");
        lookup
            .on_endpoint(&host.id(), WAIT)
            .await
            .expect("the host's record");

        let served = host.clone();
        let serving = tokio::spawn(async move {
            let connection = served.accept().await.expect("an incoming connection");
            let connection = connection.await.expect("the handshake");
            connection.closed().await;
        });
        let connection = tokio::time::timeout(WAIT, dialer.connect(host.id(), ECHO))
            .await
            .expect("the dial ends")
            .expect("a connection by id alone");
        let paths = connection.paths();
        assert!(!paths.is_empty() && paths.iter().all(|path| path.is_ip()));
        connection.close(0u32.into(), b"done");
        serving.await.expect("the host's task");
    }
}
