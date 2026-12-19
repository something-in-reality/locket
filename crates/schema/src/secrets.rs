//! The sealed files of a host: one item of the declaration per host ([`ITEM`]), sealed to the
//! component on the host that places them, whose value is the encoding of [`Secrets`].

use std::collections::BTreeMap;
use std::fmt;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

/// The name of the item that holds a host's [`Secrets`].
pub const ITEM: &str = "secrets";

/// The files a host reads from its secrets directory, and the token files kept fresh there. Each
/// path is relative to the directory: a module's secret at `<name>`, a user's at
/// `<user>/<name>`, a bucket's access at `buckets/<bucket>/<file>`, and a guest's credential at
/// `<guest>.cred`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Secrets {
    /// Each file, by its path, with its contents.
    pub files: BTreeMap<String, Vec<u8>>,
    /// Each file in which a token is kept fresh, by its path, with the token's audience.
    pub tokens: BTreeMap<String, String>,
}

impl fmt::Debug for Secrets {
    /// Writes the path of each file and the tokens, and omits each file's contents.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets")
            .field("files", &self.files.keys().collect::<Vec<_>>())
            .field("tokens", &self.tokens)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn a_hosts_secrets_show_their_paths_and_not_their_contents() {
        let secrets = Secrets {
            files: BTreeMap::from([("resend-key".to_owned(), b"re_1".to_vec())]),
            tokens: BTreeMap::from([("buckets/backup/token".to_owned(), "aud".to_owned())]),
        };
        let shown = format!("{secrets:?}");
        assert_eq!(
            shown,
            r#"Secrets { files: ["resend-key"], tokens: {"buckets/backup/token": "aud"} }"#
        );
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Secrets 72dd64fd1ea4636f
        "#]]
        .assert_eq(&schemas!(Secrets));
    }
}
