//! The rewrap: one plaintext to one blob per host in its audience, each
//! sealed under that host's own derived key. Pure in the seed, the audience
//! and the bytes — reading the intake and committing the blobs belong to the
//! verb that calls this.

use std::collections::BTreeMap;
use std::path::PathBuf;

use identity::{Name, Seed};
use lock::{Cluster, Hash};

use crate::envelope::seal;

/// The directory a cluster commits its rewrapped blobs to.
const SECRETS: &str = "secrets";

/// One rewrapped secret: the bytes a host opens, and the content address they
/// are committed, ingested and fetched under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    bytes: Vec<u8>,
    hash: Hash,
}

impl Blob {
    /// The blob's content address.
    pub fn hash(&self) -> Hash {
        self.hash
    }

    /// The sealed bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The sealed bytes, consuming the blob — what a verb commits and what
    /// the cache writes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Bytes address themselves, so a blob is minted from them and never from a
/// hash a caller carries.
impl From<Vec<u8>> for Blob {
    fn from(bytes: Vec<u8>) -> Self {
        let hash = Hash::of(&bytes);
        Blob { bytes, hash }
    }
}

impl AsRef<[u8]> for Blob {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// Seal `plaintext` for every host in `audience`, each under the key its own
/// seed derives. One blob, one opener: no blob names its audience, and a host
/// that was not sealed for holds nothing that opens.
pub fn rewrap<'a>(
    cluster: &Seed<identity::Cluster>,
    audience: impl IntoIterator<Item = &'a Name>,
    plaintext: &[u8],
) -> BTreeMap<Name, Blob> {
    audience
        .into_iter()
        .map(|host| {
            let sealed = seal(&cluster.child(host).secret_key(), plaintext);
            (host.clone(), Blob::from(sealed))
        })
        .collect()
}

/// Where a cluster commits a blob: `clusters/<name>/secrets/<hash>`. The one
/// spelling of the layout the lock's hashes address and the builder ingests
/// from.
pub fn path(cluster: &Cluster, hash: Hash) -> PathBuf {
    cluster.dir().join(SECRETS).join(hash.to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::str::FromStr;

    use super::*;
    use crate::envelope::open;

    fn name(text: &str) -> Name {
        Name::from_str(text).unwrap()
    }

    fn audience() -> BTreeSet<Name> {
        BTreeSet::from([name("dev-3"), name("local-server")])
    }

    /// The rewrap is the audience: one blob per host, each opening with that
    /// host's seed and with no other in the cluster.
    #[test]
    fn each_host_opens_its_own_blob() {
        let cluster = Seed::<identity::Cluster>::generate();
        let blobs = rewrap(&cluster, &audience(), b"hunter2");
        assert_eq!(blobs.keys().cloned().collect::<BTreeSet<_>>(), audience());
        for (host, blob) in &blobs {
            let key = cluster.child(host).secret_key();
            assert_eq!(open(&key, blob.as_bytes()).unwrap().as_slice(), b"hunter2");
            for other in audience().iter().filter(|h| *h != host) {
                assert!(open(&cluster.child(other).secret_key(), blob.as_bytes()).is_err());
            }
        }
    }

    /// A sibling cluster derives none of these keys, so a blob sealed in one
    /// cluster is unreachable from another — structurally, not by policy.
    #[test]
    fn a_sibling_cluster_opens_nothing() {
        let root = Seed::<identity::Root>::generate();
        let blobs = rewrap(&root.child(&name("dev")), &audience(), b"hunter2");
        let sibling = root.child(&name("prod"));
        for (host, blob) in &blobs {
            assert!(open(&sibling.child(host).secret_key(), blob.as_bytes()).is_err());
        }
    }

    /// A blob addresses its own bytes, and two seals of one plaintext are two
    /// addresses — the nonce is per-seal.
    #[test]
    fn a_blob_addresses_its_bytes() {
        let cluster = Seed::<identity::Cluster>::generate();
        let one = rewrap(&cluster, &audience(), b"hunter2");
        let two = rewrap(&cluster, &audience(), b"hunter2");
        for host in audience() {
            assert_eq!(one[&host].hash(), Hash::of(one[&host].as_bytes()));
            assert_ne!(one[&host].hash(), two[&host].hash());
        }
    }

    /// The layout is one spelling: a cluster commits a blob at
    /// `clusters/<name>/secrets/<hash>`, which the lock's hashes address and
    /// the builder ingests from.
    #[test]
    fn a_blob_is_committed_under_its_clusters_secrets() {
        let repo = tempfile::tempdir().expect("tempdir");
        let dir = repo.path().join("clusters/dev");
        std::fs::create_dir_all(&dir).expect("the cluster directory");
        std::fs::write(dir.join("cluster.toml"), "").expect("the declaration");
        let cluster = Cluster::open(&dir).expect("the cluster");
        let hash = Hash::of(b"a sealed blob");
        assert!(
            path(&cluster, hash).ends_with(format!("clusters/dev/secrets/{hash}")),
            "{}",
            path(&cluster, hash).display()
        );
    }

    /// An empty audience is an empty rewrap: a secret no host carries has no
    /// blob to commit.
    #[test]
    fn an_unplaced_secret_rewraps_to_nothing() {
        let cluster = Seed::<identity::Cluster>::generate();
        assert!(rewrap(&cluster, &BTreeSet::new(), b"hunter2").is_empty());
    }
}
