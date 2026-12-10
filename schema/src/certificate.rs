//! `locket:certificate@1`: each edge's certificate of each of its names, and the order of its
//! next. `reverse-proxy` publishes it.

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Error, Event, Name, TopicName};

/// An edge's certificate of a name, and the TLS-ALPN-01 challenge of the order of its next.
///
/// Its private key derives on its host, from `reverse-proxy`'s key there and the name, so a
/// certificate is its host's alone: only the edge on `host` publishes its events. The challenge
/// is every edge's to answer, since the CA may connect to any host the name points at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Certificate {
    /// The host of the edge whose certificate it is.
    pub host: Name,
    /// The DNS name it is for.
    pub name: String,
    /// The certificate and its issuers, as PEM; `None` until the first is issued. An event of an
    /// order in flight keeps the chain it replaces, which is served until the next is issued.
    pub chain: Option<String>,
    /// The SHA-256 digest of the key authorization of the TLS-ALPN-01 challenge (RFC 8737) of the
    /// order in flight; `None` where none is.
    pub challenge: Option<[u8; 32]>,
}

/// The key of a [`Certificate`]: its host and its name, written `host name`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    /// The host of the edge.
    pub host: Name,
    /// The DNS name.
    pub name: String,
}

impl fmt::Display for Key {
    /// Writes the key as `host name`: `edge app.example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.host, self.name)
    }
}

impl FromStr for Key {
    type Err = Error;

    /// Parses the key as [`Display`](fmt::Display) writes it.
    fn from_str(s: &str) -> Result<Key, Error> {
        let invalid = || Error::Reject(format!("invalid certificate key `{s}`"));
        let (host, name) = s.split_once(' ').ok_or_else(invalid)?;
        if name.is_empty() || name.contains(' ') {
            return Err(invalid());
        }
        Ok(Key {
            host: host.parse().map_err(|_| invalid())?,
            name: name.into(),
        })
    }
}

impl Event for Certificate {
    const TOPIC: TopicName = TopicName::from_static("locket:certificate@1");
    type Key = Key;

    fn key(&self) -> Key {
        Key {
            host: self.host.clone(),
            name: self.name.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn a_key_is_written_and_parsed() {
        let key = Key {
            host: Name::from_static("edge"),
            name: "app.example.org".into(),
        };
        assert_eq!(key.to_string(), "edge app.example.org");
        assert_eq!(key.to_string().parse::<Key>(), Ok(key));
        for invalid in ["edge", " app.example.org", "edge ", "edge a b"] {
            assert!(invalid.parse::<Key>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Certificate 0bbd39375e33d72e
        "#]]
        .assert_eq(&schemas!(Certificate));
    }
}
