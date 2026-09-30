//! What nix answers for a store path, and the document a binary cache serves
//! it as.

#[cfg(feature = "fixture")]
use std::fmt;

use serde::Deserialize;

use crate::hash::{CaHash, NixHash};
use crate::signature::Signature;
use protocol::StorePath;

/// What `nix path-info` answers for one store path.
///
/// The narinfo fields: what a substituting host reads to fetch a path and
/// check what it fetched.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathInfo {
    /// The hash of the path's NAR.
    pub nar_hash: NixHash,
    /// The bytes of the path's NAR.
    pub nar_size: u64,
    /// Every store path this one refers to, itself included where it does.
    #[serde(default)]
    pub references: Vec<StorePath>,
    /// The signatures a substituter supplied, carried through unverified.
    #[serde(default)]
    pub signatures: Vec<Signature>,
    /// The content address, where the path has one.
    #[serde(default)]
    pub ca: Option<CaHash>,
}

/// One store path as a binary cache publishes it: `<digest>.narinfo`.
///
/// [`Display`](fmt::Display) is the exact text nix parses. belmont's cache
/// serves NARs verbatim, so `Compression` is `none` and there is no `FileHash`
/// or `FileSize`: nix reads the NAR's own hash and size for both.
#[cfg(feature = "fixture")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarInfo {
    /// The store path this describes.
    pub path: StorePath,
    /// Where the cache serves the NAR, relative to the cache's root.
    pub url: String,
    /// What nix answered for the path.
    pub info: PathInfo,
}

#[cfg(feature = "fixture")]
impl fmt::Display for NarInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let info = &self.info;
        writeln!(f, "StorePath: {}", self.path)?;
        writeln!(f, "URL: {}", self.url)?;
        writeln!(f, "Compression: none")?;
        writeln!(f, "NarHash: {}", info.nar_hash)?;
        writeln!(f, "NarSize: {}", info.nar_size)?;
        write!(f, "References: ")?;
        for (index, path) in info.references.iter().enumerate() {
            if index > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{}", path.base_name())?;
        }
        writeln!(f)?;
        for signature in &info.signatures {
            writeln!(f, "Sig: {signature}")?;
        }
        match &info.ca {
            Some(ca) => writeln!(f, "CA: {ca}"),
            None => Ok(()),
        }
    }
}
