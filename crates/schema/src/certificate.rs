//! `locket.certificate.v1` contains the certificate of each name the locket serves, keyed by the
//! name. `edge` on the first edge of the declaration ([`orderer`]) orders each certificate over
//! ACME and publishes its chain; every edge serves it, and `edge` on the host whose modules serve
//! the name writes it to files for them.
//!
//! A certificate's private key is derived from the locket's key and the name by the command,
//! which seals it to each host that uses it ([`holders`]); the topic holds only the public chain.
//! The topic keeps an event for the lifetime of a certificate, so the certificate of a name that
//! nothing serves any more expires.
//!
//! [`orderer`]: crate::edge::orderer
//! [`holders`]: crate::edge::holders

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, Hostname, TopicName};

/// The certificate of a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Certificate {
    /// The name that the certificate is for, its only subject alternative name.
    pub name: Hostname,
    /// The certificate and its issuers, as PEM.
    pub chain: String,
}

impl Event for Certificate {
    const TOPIC: TopicName = TopicName::from_static("locket.certificate.v1");
    type Key = Hostname;

    fn key(&self) -> Hostname {
        self.name.clone()
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Certificate 0c3df0528903be84
        "#]]
        .assert_eq(&schemas!(Certificate));
    }
}
