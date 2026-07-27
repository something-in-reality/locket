//! seed: the seed, its keys, its secrets.

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use zeroize::Zeroizing;

pub mod identity;
pub mod rotate;
pub mod secret;

/// The 32 bytes a key file holds — the one shape every key on disk takes, the
/// seed's and each host's alike: 64 hex characters.
pub fn read_key(path: &Path) -> Result<Zeroizing<[u8; 32]>> {
    let text = Zeroizing::new(
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
    );
    let bytes: [u8; 32] = hex::decode(text.trim())
        .with_context(|| format!("{} is not valid hex", path.display()))?
        .try_into()
        .map_err(|b: Vec<u8>| anyhow!("{} is {} bytes, want 32", path.display(), b.len()))?;
    Ok(Zeroizing::new(bytes))
}
