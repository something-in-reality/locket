//! [`Config`], the file a gateway reads, and the route of a connection by it.

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use client::control::Topology;
use client::identity::{EndpointId, Name};
use rustls::pki_types::InvalidDnsNameError;
use serde::Deserialize;
use serde_with::DeserializeFromStr;

use crate::error::{Error, Result};

/// The port the edge redirects to HTTPS on.
const REDIRECT: u16 = 80;

/// The port the edge takes HTTPS on.
const HTTPS: u16 = 443;

/// A gateway's configuration: the file its NixOS module writes into its host's system, in JSON.
///
/// The edge and a forwarder read one form. The edge's names no edge and holds every host's
/// ingress; a forwarder's names the edge's unit, the one peer it serves, and holds its own host's
/// TCP ingress and no HTTP names.
///
/// # Examples
///
/// ```
/// use gateway::Config;
///
/// let edge: Config = serde_json::from_str(r#"{
///     "http": { "www.example.com": { "host": "web", "unit": "site" } },
///     "tcp": [ {
///         "name": "mail.example.com", "port": 993, "local": 10993, "implicit-tls": true,
///         "forwarder": { "host": "mail", "unit": "gateway" }
///     } ],
///     "relay": { "name": "relay.example.com", "quic": 7842 }
/// }"#)?;
/// assert!(edge.edge.is_none());
/// let forwarder: Config = serde_json::from_str(r#"{
///     "edge": { "host": "edge", "unit": "gateway" },
///     "tcp": [ { "name": "mail.example.com", "port": 993, "local": 10993 } ]
/// }"#)?;
/// assert!(forwarder.tcp[0].forwarder.is_none());
/// assert!(serde_json::from_str::<Config>(r#"{
///     "http": { "not a name": { "host": "web", "unit": "site" } } }"#).is_err());
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// On a forwarder, the edge's unit: `gateway` of the host that sets `locket.gateway.enable`;
    /// `None` on the edge itself.
    #[serde(default)]
    pub edge: Option<Backend>,
    /// Each name the edge takes HTTPS for, with the unit that answers it on [`HTTP`](crate::HTTP).
    #[serde(default)]
    pub http: BTreeMap<DnsName, Backend>,
    /// Each TCP ingress the gateway carries.
    #[serde(default)]
    pub tcp: Vec<Tcp>,
    /// On the edge that runs the locket's relay, the relay.
    #[serde(default)]
    pub relay: Option<Relay>,
}

/// The locket's relay, which the edge runs: iroh's relay server, reached by its name on 443.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relay {
    /// The name of the locket's relay URL, `https://<name>/`.
    pub name: DnsName,
    /// The UDP port of its QUIC address discovery, on every address.
    pub quic: u16,
}

/// A unit a gateway forwards to, by its host's name and its own.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backend {
    /// Its host.
    pub host: Name,
    /// Its name on the host.
    pub unit: Name,
}

/// A public port of the edge, forwarded to a port of its host's loopback.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Tcp {
    /// The name clients reach the port at.
    pub name: DnsName,
    /// The edge's port.
    pub port: u16,
    /// The port of its host's loopback the connection is delivered to.
    pub local: u16,
    /// Whether a connection opens with TLS, which the service terminates; the edge routes it by
    /// its ClientHello's name.
    #[serde(default)]
    pub implicit_tls: bool,
    /// The forwarder of its host, which delivers it; `None` for this host's own, delivered here.
    #[serde(default)]
    pub forwarder: Option<Backend>,
}

/// A DNS name as a ClientHello's server name carries it, in lowercase.
///
/// # Examples
///
/// ```
/// use gateway::DnsName;
///
/// let name: DnsName = "Mail.Example.com".parse()?;
/// assert_eq!(name.as_str(), "mail.example.com");
/// assert!("192.0.2.1".parse::<DnsName>().is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr)]
pub struct DnsName(String);

/// Where a connection to a port of the edge goes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Route<'a> {
    /// Port 80: redirected to HTTPS.
    Redirect,
    /// TLS terminated for an HTTP ingress name.
    Https(&'a DnsName),
    /// A TCP ingress, forwarded whole.
    Tcp(&'a Tcp),
    /// The locket's relay, by its name on 443.
    Relay,
}

impl Config {
    /// Reads the configuration at `path`.
    ///
    /// # Errors
    ///
    /// [`Error::Read`] if the file cannot be read, and [`Error::Parse`] if it is not a
    /// configuration.
    pub fn read(path: impl AsRef<Path>) -> Result<Config> {
        let path = path.as_ref();
        let read = std::fs::read(path).map_err(|source| Error::Read {
            path: path.to_owned(),
            source,
        })?;
        serde_json::from_slice(&read).map_err(|source| Error::Parse {
            path: path.to_owned(),
            source,
        })
    }

    /// Returns the ports the edge binds: 80, 443 and each TCP ingress's; none on a forwarder.
    pub(crate) fn ports(&self) -> BTreeSet<u16> {
        if self.edge.is_some() {
            return BTreeSet::new();
        }
        let tcp = self.tcp.iter().map(|tcp| tcp.port);
        [REDIRECT, HTTPS].into_iter().chain(tcp).collect()
    }

    /// Returns whether a connection to `port` is routed by its ClientHello's name: on 443, and on
    /// the port of an ingress with implicit TLS.
    pub(crate) fn named(&self, port: u16) -> bool {
        port == HTTPS
            || self
                .tcp
                .iter()
                .any(|tcp| tcp.port == port && tcp.implicit_tls)
    }

    /// Returns the route of a connection to `port` whose ClientHello names `name`: the TCP
    /// ingress of the port and name, or of the port alone for one without TLS; on 443 the relay
    /// or the HTTP ingress of the name; on 80 the redirect.
    pub(crate) fn route(&self, port: u16, name: Option<&str>) -> Option<Route<'_>> {
        if port == REDIRECT {
            return Some(Route::Redirect);
        }
        let tcp = self
            .tcp
            .iter()
            .find(|tcp| tcp.port == port && (!tcp.implicit_tls || name == Some(tcp.name.as_str())));
        if let Some(tcp) = tcp {
            return Some(Route::Tcp(tcp));
        }
        let name = name.filter(|_| port == HTTPS)?;
        if self
            .relay
            .as_ref()
            .is_some_and(|relay| relay.name.as_str() == name)
        {
            return Some(Route::Relay);
        }
        let (name, _) = self.http.get_key_value(name)?;
        Some(Route::Https(name))
    }
}

impl Backend {
    /// Returns the unit's endpoint in `topology`, or `None` while it declares no such unit.
    #[must_use]
    pub fn resolve(&self, topology: &Topology) -> Option<EndpointId> {
        let host = topology.hosts().get(&self.host)?;
        let mut units = topology.units().iter();
        let unit = units.find(|unit| unit.host == *host && unit.name == self.unit)?;
        Some(unit.id.into())
    }
}

impl fmt::Display for Backend {
    /// Writes the unit and its host.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unit `{}` of host `{}`", self.unit, self.host)
    }
}

impl DnsName {
    /// Returns the name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for DnsName {
    type Err = InvalidDnsNameError;

    /// Parses a DNS name, as rustls reads a server name.
    ///
    /// # Errors
    ///
    /// [`InvalidDnsNameError`] if the text is no DNS name, as an IP address is not.
    fn from_str(text: &str) -> Result<DnsName, InvalidDnsNameError> {
        let name = rustls::pki_types::DnsName::try_from(text)?;
        Ok(DnsName(name.as_ref().to_ascii_lowercase()))
    }
}

impl fmt::Display for DnsName {
    /// Writes the name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Borrow<str> for DnsName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> DnsName {
        text.parse().expect("a DNS name")
    }

    fn backend(host: &str) -> Backend {
        Backend {
            host: host.parse().expect("a host's name"),
            unit: "gateway".parse().expect("a unit's name"),
        }
    }

    fn tcp(text: &str, port: u16, implicit_tls: bool) -> Tcp {
        Tcp {
            name: name(text),
            port,
            local: 10_000 + port,
            implicit_tls,
            forwarder: Some(backend("mail")),
        }
    }

    // 80 redirects; a plain port goes to its ingress whatever the name; a TLS port to the ingress
    // its ClientHello names; 443 to a TCP ingress of the name, else to HTTPS for an HTTP name;
    // any other name nowhere.
    #[test]
    fn a_connection_is_routed_by_port_then_name() {
        let config = Config {
            edge: None,
            http: BTreeMap::from([(name("www.example.com"), backend("web"))]),
            tcp: vec![
                tcp("mail.example.com", 25, false),
                tcp("mail.example.com", 993, true),
                tcp("jmap.example.com", 443, true),
            ],
            relay: Some(Relay {
                name: name("relay.example.com"),
                quic: 7842,
            }),
        };
        let [smtp, imaps, jmap] = [&config.tcp[0], &config.tcp[1], &config.tcp[2]];
        assert_eq!(config.ports(), BTreeSet::from([25, 80, 443, 993]));
        assert!(config.named(443) && config.named(993) && !config.named(25));
        assert_eq!(config.route(80, None), Some(Route::Redirect));
        assert_eq!(config.route(25, None), Some(Route::Tcp(smtp)));
        let route = config.route(993, Some("mail.example.com"));
        assert_eq!(route, Some(Route::Tcp(imaps)));
        assert_eq!(config.route(993, Some("www.example.com")), None);
        let route = config.route(443, Some("jmap.example.com"));
        assert_eq!(route, Some(Route::Tcp(jmap)));
        let route = config.route(443, Some("www.example.com"));
        assert_eq!(route, Some(Route::Https(&name("www.example.com"))));
        assert_eq!(
            config.route(443, Some("relay.example.com")),
            Some(Route::Relay)
        );
        assert_eq!(config.route(443, Some("other.example.com")), None);
        assert_eq!(config.route(443, None), None);
    }
}
