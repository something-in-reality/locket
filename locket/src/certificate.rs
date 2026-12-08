//! `locket:certificate@1`: the certificate of each name, and the order of its next. `reverse-proxy`
//! publishes it.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::Event;

/// A name's certificate, and the TLS-ALPN-01 challenge of the order of its next.
///
/// Its private key derives from `reverse-proxy`'s key and the name. A replica of `reverse-proxy`
/// that orders a name's certificate first publishes the name's newest event again, conditioned on
/// that event's offset, so that one replica orders it at a time: the time of that event is when
/// the order began.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Certificate {
    /// The DNS name it is for.
    pub name: String,
    /// The certificate and its issuers, as PEM; `None` until the first is issued.
    pub chain: Option<String>,
    /// The SHA-256 digest of the key authorization of the TLS-ALPN-01 challenge (RFC 8737) of the
    /// order in flight, which every replica answers; `None` where none is.
    pub challenge: Option<[u8; 32]>,
}

impl Event for Certificate {
    const TOPIC: &'static str = "locket:certificate@1";
    type Key = String;

    fn key(&self) -> String {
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
            Certificate ccb477f775acaa58
        "#]].assert_eq(&schemas!(Certificate));
    }
}
