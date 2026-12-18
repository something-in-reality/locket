//! `locket.certificate.v4` contains the certificate of each name the locket serves, keyed by the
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

use crate::declaration::Declaration;
use crate::{Event, Hostname, Name, TopicName};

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
    const TOPIC: TopicName = TopicName::from_static("locket.certificate.v4");
    type Key = Hostname;

    fn key(&self) -> Hostname {
        self.name.clone()
    }

    /// Returns whether `host` is the orderer: it alone writes certificates.
    fn writes(declaration: &Declaration, host: &Name, _: &Hostname) -> bool {
        crate::edge::orderer(declaration) == Some(host)
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;
    use crate::test::{CLOUD, GUEST, HOSTNAME, declaration};

    #[test]
    fn a_certificate_is_written_by_the_orderer_alone() {
        let mut declaration = declaration();
        let writes =
            |declaration: &Declaration, host| Certificate::writes(declaration, &host, &HOSTNAME);
        assert_eq!(
            [CLOUD, GUEST].map(|host| writes(&declaration, host)),
            [true, false]
        );
        declaration.edges = vec![GUEST, CLOUD];
        assert_eq!(
            [CLOUD, GUEST].map(|host| writes(&declaration, host)),
            [false, true]
        );
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Certificate 0c3df0528903be84
        "#]]
        .assert_eq(&schemas!(Certificate));
    }
}
