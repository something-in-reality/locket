//! [`Prefetched`]: what `nix flake prefetch --json` answers.

use serde::Deserialize;

use crate::nar_hash::NarHash;
use crate::store_path::StorePath;
use crate::tree::Tree;

/// What a prefetch answers: the tree it put into the store, and what the reference locked to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "Printed")]
pub struct Prefetched {
    /// The tree in the store, pinned by its NAR hash.
    pub tree: Tree,
    /// What the reference locked to.
    pub locked: Locked,
}

/// The locked half of a prefetch.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Locked {
    /// The revision, in 40 hex characters, for a reference to a git repository.
    pub rev: Option<String>,
}

/// The document nix prints.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Printed {
    store_path: StorePath,
    hash: NarHash,
    locked: Locked,
}

impl From<Printed> for Prefetched {
    fn from(printed: Printed) -> Self {
        Prefetched {
            tree: Tree::new(printed.store_path, printed.hash),
            locked: printed.locked,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FlakeRef;

    // `nix flake prefetch --json`, as Nix 2.34.8 printed it.
    #[test]
    fn prefetch_reads_as_nix_prints_it() {
        let prefetched: Prefetched = serde_json::from_str(
            r#"{"hash":"sha256-Vy1rq5AaRuLzOxct8nz4T6wlgyUR7zLU309k9mBC768=","locked":{"lastModified":1681028828,"owner":"nix-systems","repo":"default","rev":"da67096a3b9bf56a91d16901293e51ba5b49a27e","type":"github"},"original":{"owner":"nix-systems","repo":"default","type":"github"},"storePath":"/nix/store/yj1wxm9hh8610iyzqnz75kvs6xl8j3my-source"}"#,
        )
        .expect("the document");
        assert_eq!(
            FlakeRef::from(&prefetched.tree).to_string(),
            "path:/nix/store/yj1wxm9hh8610iyzqnz75kvs6xl8j3my-source?narHash=sha256-Vy1rq5AaRuLzOxct8nz4T6wlgyUR7zLU309k9mBC768="
        );
        assert_eq!(
            prefetched.locked.rev.as_deref(),
            Some("da67096a3b9bf56a91d16901293e51ba5b49a27e")
        );
    }
}
