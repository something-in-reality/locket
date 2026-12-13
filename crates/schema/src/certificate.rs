//! `locket:certificate@3` contains each edge's certificate for each name it serves, and
//! `locket:order@2` contains the ACME order for a name's next certificate. Across all edges, only
//! one order per name is in progress at a time. `reverse-proxy` publishes both topics.
//!
//! Both topics keep an event for the lifetime of a certificate: an edge orders and renews the
//! certificate of each name it serves within that time, and the certificate and order of a name
//! that no edge serves any more expire.
//!
//! A certificate's private key is derived on its host, from the key of `reverse-proxy` on that
//! host and the name, so each certificate belongs to one edge, and every edge orders its own. The
//! CA may connect to any edge that a name points to, so every edge responds to the challenge of
//! the order in progress for the name, and the edges take turns ordering a name: an edge claims
//! the order with an append conditional on the name's latest order, and each event of the order
//! reserves the name for a period starting at its log time.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::Declaration;
use crate::nix::Attempt;
use crate::{Event, Hostname, Name, ParseError, TopicName};

/// An edge's certificate for a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Certificate {
    /// The host of the edge that owns the certificate.
    pub host: Name,
    /// The name that the certificate is for.
    pub name: Hostname,
    /// The certificate and its issuers, as PEM.
    pub chain: String,
}

/// The key of a [`Certificate`]: its host and its name, written as `host name`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    /// The host of the edge.
    pub host: Name,
    /// The name.
    pub name: Hostname,
}

impl fmt::Display for Key {
    /// Writes the key as `host name`, such as `cloud example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.host, self.name)
    }
}

impl FromStr for Key {
    type Err = ParseError;

    /// Parses a key in the form written by [`Display`](fmt::Display).
    fn from_str(s: &str) -> Result<Key, ParseError> {
        let invalid = || ParseError::new("certificate key (`host name`)", s);
        let (host, name) = s.split_once(' ').ok_or_else(invalid)?;
        Ok(Key {
            host: host.parse().map_err(|error| invalid().with_source(error))?,
            name: name.parse().map_err(|error| invalid().with_source(error))?,
        })
    }
}

impl Event for Certificate {
    const TOPIC: TopicName = TopicName::from_static("locket:certificate@3");
    type Key = Key;

    fn key(&self) -> Key {
        Key {
            host: self.host.clone(),
            name: self.name.clone(),
        }
    }

    /// Returns whether `host` is the host named by `key` and is an edge: an edge may only write
    /// its own certificates.
    fn writes(declaration: &Declaration, host: &Name, key: &Key) -> bool {
        key.host == *host && declaration.edges.contains(host)
    }
}

/// An edge's ACME order for the certificate of a name, at one stage. The event's author is the
/// edge that places the order, and the ordered certificate belongs to that edge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Order {
    /// The ordered name.
    pub name: Hostname,
    /// The number of this order among the name's orders since the last one that ended with a
    /// certificate: 1 if there is no previous order or the previous order ended with a
    /// certificate, otherwise one more than the previous order, which failed or did not end
    /// within its lease.
    pub attempt: u64,
    /// The stage of the order.
    pub stage: OrderStage,
}

impl Order {
    /// Returns the order as an [`Attempt`] with its number, in the form read by
    /// [`due`](crate::nix::due).
    pub fn attempt(&self) -> Attempt {
        Attempt {
            serial: self.attempt,
            ended: matches!(self.stage, OrderStage::Done(_)),
        }
    }

    /// Returns the number of the next order.
    pub fn next(&self) -> u64 {
        match self.stage {
            OrderStage::Done(Ok(())) => 1,
            _ => self.attempt + 1,
        }
    }
}

/// The stage of an order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum OrderStage {
    /// The edge has claimed the name and is starting the order at the ACME directory.
    Ordering,
    /// The directory's TLS-ALPN-01 challenge (RFC 8737) is pending, and every edge serves it.
    Challenged {
        /// The SHA-256 digest of the challenge's key authorization.
        digest: [u8; 32],
    },
    /// The order ended: `Ok` if the edge published the certificate, otherwise the reason it did
    /// not.
    Done(Result<(), OrderError>),
}

/// The reason an order ended without a certificate, as reported by the edge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
#[error("{0}")]
pub struct OrderError(pub String);

impl Event for Order {
    const TOPIC: TopicName = TopicName::from_static("locket:order@2");
    type Key = Hostname;

    fn key(&self) -> Hostname {
        self.name.clone()
    }

    /// Returns whether `host` is an edge: every edge serves each name that an edge orders.
    fn writes(declaration: &Declaration, host: &Name, _: &Hostname) -> bool {
        declaration.edges.contains(host)
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;
    use crate::test::{CLOUD, GUEST, HOSTNAME, declaration};

    #[test]
    fn a_certificate_key_round_trips_through_its_text() {
        let key = Key {
            host: CLOUD,
            name: HOSTNAME,
        };
        assert_eq!(key.to_string().parse::<Key>().ok(), Some(key));
        assert!("cloud".parse::<Key>().is_err());
        assert!("cloud Example.org".parse::<Key>().is_err());
    }

    #[test]
    fn a_certificate_is_written_by_the_edge_its_key_names_and_an_order_by_any_edge() {
        let declaration = declaration();
        let key = |host| Key {
            host,
            name: HOSTNAME,
        };
        let certificates = [
            (CLOUD, key(CLOUD)),
            (GUEST, key(GUEST)),
            (GUEST, key(CLOUD)),
        ]
        .map(|(host, key)| Certificate::writes(&declaration, &host, &key));
        assert_eq!(certificates, [true, false, false]);
        let orders = [CLOUD, GUEST].map(|host| Order::writes(&declaration, &host, &HOSTNAME));
        assert_eq!(orders, [true, false]);
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Certificate c703fc296ca073ed
            Order 5d9a7abe9d96aad6
            OrderStage 60fc026a83a27c72
        "#]]
        .assert_eq(&schemas!(Certificate, Order, OrderStage));
    }
}
