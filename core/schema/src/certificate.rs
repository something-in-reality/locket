//! `locket.certificate.v1`: the certificate of each hostname, which the proxy orders.
//!
//! The proxy derives the private key by the hostname, and seals it to the host whose modules serve the
//! name ([`readers`](crate::proxy::readers)).

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, Hostname, TopicName};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Certificate {
    pub name: Hostname,
    /// The certificate and its issuers, as PEM.
    pub chain: String,
    /// The private key, an age file of PKCS #8 in PEM, or `None` where only the proxy uses it.
    pub key: Option<Vec<u8>>,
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
            Certificate 2a4a99b1cf72348f
        "#]]
        .assert_eq(&schemas!(Certificate));
    }
}
