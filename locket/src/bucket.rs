//! `locket:bucket@1`: object storage. `cloudflare` and `google-cloud` handle it.

use std::collections::BTreeMap;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::provider::Resource;

/// A bucket of object storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Bucket {
    /// Its name in the account.
    pub name: String,
    /// The provider's settings for it, as its module states them.
    pub settings: BTreeMap<String, String>,
}

impl Resource for Bucket {
    const PACKAGE: &'static str = "locket:bucket@1";
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Bucket 0ca272f1051a0f13
        "#]].assert_eq(&schemas!(Bucket));
    }
}
