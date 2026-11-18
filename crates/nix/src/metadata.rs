//! [`Metadata`]: what `nix flake metadata --json` answers.

use serde::Deserialize;

use crate::flake_ref::FlakeRef;
use crate::nar_hash::NarHash;
use crate::store_path::StorePath;
use crate::tree::Tree;

/// What nix answers of a flake reference it resolves: the tree it put into the store, and the
/// locked reference, nix's `url`, which names that tree wherever the reference's source is
/// reachable.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "Printed")]
pub struct Metadata {
    /// The tree in the store, pinned by its NAR hash.
    pub(crate) tree: Tree,
    /// The reference locked to the tree, as nix writes it: a revision in place of a branch, and
    /// the NAR hash.
    pub locked: FlakeRef,
}

/// The document nix prints.
#[derive(Deserialize)]
struct Printed {
    path: StorePath,
    url: FlakeRef,
    locked: Locked,
}

/// The locked half of the document.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Locked {
    nar_hash: NarHash,
}

impl From<Printed> for Metadata {
    fn from(printed: Printed) -> Self {
        Metadata {
            tree: Tree::new(printed.path, printed.locked.nar_hash),
            locked: printed.url,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // `nix flake metadata --json`, as Nix 2.34.9 printed it.
    #[test]
    fn metadata_reads_as_nix_prints_it() {
        let metadata: Metadata = serde_json::from_str(
            r#"{"description":"Externally extensible flake systems","fingerprint":"dae52c20c00d9250247b503486eb9d9622126f4cfadcd5049dca5921091b1e87","lastModified":1791244623,"locked":{"__final":true,"lastModified":1791244623,"narHash":"sha256-uuanbkFk8a313Zfrxdcz8Us/yQtaxNnKJtX8v0ZPpd8=","owner":"nix-systems","repo":"default","rev":"d36eeed142f88b5a636f2e3856a53c61654cf29b","type":"github"},"locks":{"nodes":{"root":{}},"root":"root","version":7},"original":{"owner":"nix-systems","repo":"default","type":"github"},"originalUrl":"github:nix-systems/default","path":"/nix/store/3wgddllhk35g2vr8ybjczx2lkqnrsjw5-source","resolved":{"owner":"nix-systems","repo":"default","type":"github"},"resolvedUrl":"github:nix-systems/default","revision":"d36eeed142f88b5a636f2e3856a53c61654cf29b","url":"github:nix-systems/default/d36eeed142f88b5a636f2e3856a53c61654cf29b?narHash=sha256-uuanbkFk8a313Zfrxdcz8Us/yQtaxNnKJtX8v0ZPpd8%3D"}"#,
        )
        .expect("the document");
        assert_eq!(
            metadata.locked.to_string(),
            "github:nix-systems/default/d36eeed142f88b5a636f2e3856a53c61654cf29b?narHash=sha256-uuanbkFk8a313Zfrxdcz8Us/yQtaxNnKJtX8v0ZPpd8%3D"
        );
        assert_eq!(
            FlakeRef::from(&metadata.tree).to_string(),
            "path:/nix/store/3wgddllhk35g2vr8ybjczx2lkqnrsjw5-source?narHash=sha256-uuanbkFk8a313Zfrxdcz8Us/yQtaxNnKJtX8v0ZPpd8="
        );
    }
}
