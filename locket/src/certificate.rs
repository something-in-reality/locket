//! `locket:certificate@1`: the certificate of each name. `reverse-proxy` publishes it.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::Event;

/// A name's certificate. Its private key derives from `reverse-proxy`'s key and the name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Certificate {
    /// The DNS name it is for.
    pub name: String,
    /// The certificate and its issuers, as PEM.
    pub chain: String,
    /// When it expires, in seconds since the Unix epoch.
    pub not_after: u64,
}

impl Event for Certificate {
    const TOPIC: &'static str = "locket:certificate@1";
    type Key = String;

    fn key(&self) -> String {
        self.name.clone()
    }
}
