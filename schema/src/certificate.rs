//! `locket:certificate@3`: each edge's certificate of each name it serves; and `locket:order@2`:
//! the ACME order of a name's next certificate, of which one is in flight at a time across the
//! edges. `reverse-proxy` publishes both.
//!
//! Both topics keep an event for a certificate's lifetime: an edge orders and renews each name it
//! serves within it, and the certificate and order of a name no edge serves any more expire.
//!
//! A certificate's private key derives on its host, from `reverse-proxy`'s key there and the
//! name, so a certificate is its edge's alone, and every edge orders its own. The CA may connect
//! to any edge a name points at, so every edge answers the challenge of the order in flight for
//! the name, and the edges take a name's order in turn: an edge takes it by an append conditional
//! on the name's newest order, and each event of the order holds the name for a while from its
//! log time.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::Declaration;
use crate::nix::Attempt;
use crate::{Event, Hostname, Name, ParseError, TopicName};

/// An edge's certificate of a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Certificate {
    /// The host of the edge whose certificate it is.
    pub host: Name,
    /// The name it is for.
    pub name: Hostname,
    /// The certificate and its issuers, as PEM.
    pub chain: String,
}

/// The key of a [`Certificate`]: its host and its name, written `host name`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    /// The host of the edge.
    pub host: Name,
    /// The name.
    pub name: Hostname,
}

impl fmt::Display for Key {
    /// Writes the key as `host name`: `cloud example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.host, self.name)
    }
}

impl FromStr for Key {
    type Err = ParseError;

    /// Parses the key as [`Display`](fmt::Display) writes it.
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

    /// Returns whether `host` is the host `key` names, and an edge: a certificate is its edge's
    /// own.
    fn writes(declaration: &Declaration, host: &Name, key: &Key) -> bool {
        key.host == *host && declaration.edges.contains(host)
    }
}

/// An edge's ACME order of the certificate of a name, at one stage. Its author is the edge that
/// orders, and the certificate it orders is that edge's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Order {
    /// The name ordered.
    pub name: Hostname,
    /// Its ordinal among the name's orders since the last that ended with a certificate: 1 where
    /// none is before it or the one before ended with a certificate, and else one more than the
    /// one before, which failed or was not ended within its lease.
    pub attempt: u64,
    /// How far it is.
    pub stage: OrderStage,
}

impl Order {
    /// Returns it as an attempt of its ordinal, as [`due`](crate::nix::due) reads it.
    pub fn attempt(&self) -> Attempt {
        Attempt {
            serial: self.attempt,
            ended: matches!(self.stage, OrderStage::Done(_)),
        }
    }

    /// Returns the ordinal of the order that follows it.
    pub fn next(&self) -> u64 {
        match self.stage {
            OrderStage::Done(Ok(())) => 1,
            _ => self.attempt + 1,
        }
    }
}

/// How far an order is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum OrderStage {
    /// The edge has taken the name, and begins the order at the ACME directory.
    Ordering,
    /// The directory's TLS-ALPN-01 challenge (RFC 8737) is to be answered: every edge serves it.
    Challenged {
        /// The SHA-256 digest of the challenge's key authorization.
        digest: [u8; 32],
    },
    /// The order ended: `Ok` where the edge published the certificate, or why it did not.
    Done(Result<(), OrderError>),
}

/// Why an order ended without a certificate: the edge's report of what failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
#[error("{0}")]
pub struct OrderError(pub String);

impl Event for Order {
    const TOPIC: TopicName = TopicName::from_static("locket:order@2");
    type Key = Hostname;

    fn key(&self) -> Hostname {
        self.name.clone()
    }

    /// Returns whether `host` is an edge: every edge serves each name an edge orders.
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
