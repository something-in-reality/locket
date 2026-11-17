//! A path's state as one host holds it: [`Version`], the value of a home entry, and its
//! [`Vector`], whose partial order is the causal order of versions.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use iroh_blobs::Hash;
use iroh_docs::AuthorId;
use serde::{Deserialize, Serialize};

/// A path's state as one host holds it: what the path is, its modification time, and the changes
/// each author has made to it. Persisted as a blob, which an entry names by hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Version {
    /// What the path is.
    pub(crate) node: Node,
    /// The modification time, in nanoseconds since the Unix epoch.
    pub(crate) time: u64,
    /// The changes each author has made to the path.
    pub(crate) vector: Vector,
}

impl identity::Format for Version {
    const NAME: &'static str = "a home version";
}

/// What a path is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Node {
    /// A regular file: its content's hash and size, and its permission bits.
    Regular { content: Hash, size: u64, mode: u32 },
    /// A symbolic link, and its target's bytes.
    Symlink { target: Vec<u8> },
    /// The path was removed.
    Removed,
}

impl Version {
    /// Returns the version that wins among versions no other dominates: a present node over a
    /// removal, then the later time, then the greater hash. Every host computes the same winner.
    pub(crate) fn precedence(&self) -> (bool, u64) {
        (self.node != Node::Removed, self.time)
    }
}

/// A version vector: the number of changes each author has made to a path.
///
/// Its [`PartialOrd`] is the causal order: `None` when each vector holds a change the other lacks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Vector(BTreeMap<AuthorId, u64>);

impl Vector {
    /// Returns this vector with one more change by `author`.
    #[must_use]
    pub(crate) fn incremented(&self, author: AuthorId) -> Vector {
        let mut vector = self.clone();
        *vector.0.entry(author).or_default() += 1;
        vector
    }
}

impl PartialOrd for Vector {
    /// Returns the causal order: each author's count compared, `None` when the comparisons
    /// disagree.
    fn partial_cmp(&self, other: &Vector) -> Option<Ordering> {
        let count = |vector: &Vector, author| vector.0.get(author).copied().unwrap_or_default();
        self.0
            .keys()
            .chain(other.0.keys())
            .map(|author| count(self, author).cmp(&count(other, author)))
            .try_fold(Ordering::Equal, |order, next| match (order, next) {
                (order, Ordering::Equal) => Some(order),
                (Ordering::Equal, next) => Some(next),
                (order, next) if order == next => Some(order),
                _ => None,
            })
    }
}

#[cfg(test)]
mod tests {
    use identity::Format as _;
    use iroh_docs::Author;

    use super::*;

    fn author(seed: u8) -> AuthorId {
        Author::from_bytes(&[seed; 32]).id()
    }

    // Vectors order by causality: a successor dominates, two successors of one vector are
    // concurrent in both directions, and a vector holding both changes dominates each.
    #[test]
    fn vectors_order_by_causality() {
        let (a, b) = (author(1), author(2));
        let base = Vector::default().incremented(a);
        let from_a = base.incremented(a);
        let from_b = base.incremented(b);
        assert_eq!(base.partial_cmp(&base), Some(Ordering::Equal));
        assert!(base < from_a);
        assert!(from_b > base);
        assert_eq!(from_a.partial_cmp(&from_b), None);
        assert_eq!(from_b.partial_cmp(&from_a), None);
        let applied = from_a.incremented(b);
        assert!(applied > from_a);
        assert!(applied > from_b);
        assert_eq!(applied.partial_cmp(&from_b.incremented(b)), None);
    }

    // The encoding of a version is pinned: the format's version, the node, the time and the
    // vector, as postcard writes them.
    #[test]
    fn version_encoding_is_pinned() {
        let vector = Vector::default()
            .incremented(author(1))
            .incremented(author(1));
        let versions = [
            Version {
                node: Node::Regular {
                    content: Hash::from_bytes([0xab; 32]),
                    size: 300,
                    mode: 0o644,
                },
                time: 1_000_000_000,
                vector: vector.clone(),
            },
            Version {
                node: Node::Symlink {
                    target: b"../x".to_vec(),
                },
                time: 1,
                vector: vector.clone(),
            },
            Version {
                node: Node::Removed,
                time: 2,
                vector,
            },
        ];
        let encoded: Vec<String> = versions
            .iter()
            .map(|version| hex::encode(version.encode()))
            .collect();
        let author = hex::encode(author(1).as_bytes());
        assert_eq!(
            encoded,
            [
                format!("0000{}ac02a4038094ebdc0301{author}02", "ab".repeat(32)),
                format!("0001042e2e2f780101{author}02"),
                format!("00020201{author}02"),
            ]
        );
        for (version, bytes) in versions.iter().zip(&encoded) {
            let bytes = hex::decode(bytes).expect("hex");
            assert_eq!(&Version::decode(&bytes).expect("a version"), version);
        }
    }
}
