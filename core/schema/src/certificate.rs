//! `locket.certificate.v2`: the certificate of each hostname, which the proxy orders.
//!
//! The proxy derives the private key by the hostname, and seals it to the host whose modules serve the
//! name ([`readers`](crate::proxy::readers)).

use serde::{Deserialize, Serialize};
use serde_with::base64::Base64;
use serde_with::serde_as;

use crate::{Event, Hostname, TopicName};

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Certificate {
    pub name: Hostname,
    /// The certificate and its issuers, as PEM.
    pub chain: String,
    /// The private key, an age file of PKCS #8 in PEM, or `None` where only the proxy uses it.
    #[serde_as(as = "Option<Base64>")]
    pub key: Option<Vec<u8>>,
}

impl Event for Certificate {
    const TOPIC: TopicName = TopicName::from_static("locket.certificate.v2");
    type Key = Hostname;

    fn key(&self) -> Option<Hostname> {
        Some(self.name.clone())
    }
}
