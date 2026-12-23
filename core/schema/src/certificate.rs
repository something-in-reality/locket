//! `locket.certificate.v1`: the public chain of each hostname's certificate, which the proxy
//! orders.
//!
//! The private key is derived from the locket's key and the hostname, and sealed to each host that
//! uses it ([`holders`](crate::proxy::holders)).

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, Hostname, TopicName};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Certificate {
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
