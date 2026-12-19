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
//! `locket.order.v1` contains each name whose last order failed ([`Order`]), keyed by the name,
//! which the orderer folds to know when it orders the name again.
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

/// The orders of a name's certificate that failed in a row. The orderer writes it after each
/// failed order of the name, and removes the name once an order succeeds; it orders the name again
/// after a wait that grows with `failures`, counted from the database's time of the event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Order {
    /// The name.
    pub name: Hostname,
    /// The number of its orders that failed in a row, at least 1.
    pub failures: u32,
}

impl Event for Order {
    const TOPIC: TopicName = TopicName::from_static("locket.order.v1");
    type Key = Hostname;

    fn key(&self) -> Hostname {
        self.name.clone()
    }

    /// Returns whether `host` is the orderer: it alone writes orders.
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
    fn certificates_and_orders_are_written_by_the_orderer_alone() {
        let mut declaration = declaration();
        let writes = |declaration: &Declaration, host| {
            let certificate = Certificate::writes(declaration, &host, &HOSTNAME);
            let order = Order::writes(declaration, &host, &HOSTNAME);
            (certificate, order)
        };
        assert_eq!(
            [CLOUD, GUEST].map(|host| writes(&declaration, host)),
            [(true, true), (false, false)]
        );
        declaration.edges = vec![GUEST, CLOUD];
        assert_eq!(
            [CLOUD, GUEST].map(|host| writes(&declaration, host)),
            [(false, false), (true, true)]
        );
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Certificate 0c3df0528903be84
            Order c83ca67263f2503b
        "#]]
        .assert_eq(&schemas!(Certificate, Order));
    }
}
