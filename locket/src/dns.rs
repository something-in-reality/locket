//! `locket:dns@1`: the DNS records of the locket's names. `cloudflare` handles it.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::provider::Resource;

/// A DNS record.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Record {
    /// The record's owner name, with no trailing dot: `mail.example.com`.
    pub name: String,
    /// Its type.
    pub kind: Kind,
    /// Its data in the type's presentation format (RFC 1035 section 5.1): an `MX` record's is
    /// `10 mail.example.com`, a `TXT` record's its text.
    pub value: String,
}

/// The type of a DNS record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
#[allow(missing_docs, reason = "each is the record type of its name")]
pub enum Kind {
    A,
    Aaaa,
    Caa,
    Cname,
    Mx,
    Ns,
    Srv,
    Tlsa,
    Txt,
}

impl Resource for Record {
    const PACKAGE: &'static str = "locket:dns@1";
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Record c92ef3174b59e63d
            Kind c02b4de06b3d0988
        "#]].assert_eq(&schemas!(Record, Kind));
    }
}
