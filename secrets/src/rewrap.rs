//! The rewrap: one plaintext to one blob per host in its audience, each
//! sealed under that host's own derived key with the secret's `src` as
//! associated data. Pure in the seed, the source, the audience and the bytes.
//! Reading the intake and committing the blobs belong to the verb that calls
//! this.

use std::collections::BTreeMap;

use identity::{Name, Seed};
use protocol::Hash;

use crate::envelope::seal;

/// One rewrapped secret: the bytes a host opens, and the content address they
/// are committed, ingested and fetched under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    bytes: Vec<u8>,
    hash: Hash,
}

impl Blob {
    /// Returns the blob's content address.
    #[must_use]
    pub fn hash(&self) -> Hash {
        self.hash
    }

    /// Returns the sealed bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns the sealed bytes, consuming the blob: what a verb commits and
    /// what the cache writes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Mints a blob from its bytes: bytes address themselves, so a blob never
/// takes a hash a caller carries.
impl From<Vec<u8>> for Blob {
    fn from(bytes: Vec<u8>) -> Self {
        let hash = Hash::new(&bytes);
        Blob { bytes, hash }
    }
}

impl AsRef<[u8]> for Blob {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// Seals `plaintext` for every host in `audience`, each under the key its own
/// seed derives, each authenticating `src`, the tree path the lock records for
/// the secret.
///
/// One blob, one opener: no blob names its audience, a host that was not sealed
/// for holds nothing that opens, and a blob presented under another source
/// opens for none.
pub fn rewrap<'a>(
    cluster: &Seed<identity::Cluster>,
    src: &str,
    audience: impl IntoIterator<Item = &'a Name>,
    plaintext: &[u8],
) -> BTreeMap<Name, Blob> {
    audience
        .into_iter()
        .map(|host| {
            let sealed = seal(&cluster.child(host).secret_key(), src.as_bytes(), plaintext);
            (host.clone(), Blob::from(sealed))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::str::FromStr;

    use super::*;
    use crate::envelope::open;

    const SRC: &str = "users/dyl/home/.config/git/credentials.secret";

    fn name(text: &str) -> Name {
        Name::from_str(text).unwrap()
    }

    fn audience() -> BTreeSet<Name> {
        BTreeSet::from([name("dev-3"), name("local-server")])
    }

    #[test]
    fn each_host_opens_its_own_blob() {
        let cluster = Seed::<identity::Cluster>::generate();
        let blobs = rewrap(&cluster, SRC, &audience(), b"hunter2");
        assert_eq!(blobs.keys().cloned().collect::<BTreeSet<_>>(), audience());
        for (host, blob) in &blobs {
            let key = cluster.child(host).secret_key();
            assert_eq!(
                open(&key, SRC.as_bytes(), blob.as_bytes())
                    .unwrap()
                    .as_slice(),
                b"hunter2"
            );
            for other in audience().iter().filter(|h| *h != host) {
                assert!(
                    open(
                        &cluster.child(other).secret_key(),
                        SRC.as_bytes(),
                        blob.as_bytes()
                    )
                    .is_err()
                );
            }
        }
    }

    // A sibling cluster derives none of these keys, so a blob sealed in one
    // cluster is unreachable from another. That is structural, not policy.
    #[test]
    fn sibling_cluster_opens_nothing() {
        let root = Seed::<identity::Root>::generate();
        let blobs = rewrap(&root.child(&name("dev")), SRC, &audience(), b"hunter2");
        let sibling = root.child(&name("prod"));
        for (host, blob) in &blobs {
            assert!(
                open(
                    &sibling.child(host).secret_key(),
                    SRC.as_bytes(),
                    blob.as_bytes()
                )
                .is_err()
            );
        }
    }

    // The seal is deterministic, so a re-author holds the committed blobs and
    // the lock's hashes still.
    #[test]
    fn blob_addresses_its_bytes() {
        let cluster = Seed::<identity::Cluster>::generate();
        let one = rewrap(&cluster, SRC, &audience(), b"hunter2");
        let two = rewrap(&cluster, SRC, &audience(), b"hunter2");
        for host in audience() {
            assert_eq!(one[&host].hash(), Hash::new(one[&host].as_bytes()));
            assert_eq!(one[&host].hash(), two[&host].hash());
        }
    }

    #[test]
    fn unplaced_secret_rewraps_to_nothing() {
        let cluster = Seed::<identity::Cluster>::generate();
        assert!(rewrap(&cluster, SRC, &BTreeSet::new(), b"hunter2").is_empty());
    }
}
