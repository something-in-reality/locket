//! This belmont's own locked reference, from the values belmont's flake passes at build time: the
//! revision when the tree was clean, the source's store path and its NAR hash.

use anyhow::{Result, anyhow};
use nix::FlakeRef;

/// The source's revision, when the flake's tree was clean.
const REVISION: Option<&str> = option_env!("BELMONT_REVISION");

/// The source's store path.
const SOURCE: Option<&str> = option_env!("BELMONT_SOURCE");

/// The source's NAR hash, in SRI.
const NAR_HASH: Option<&str> = option_env!("BELMONT_NAR_HASH");

/// Returns this belmont's locked reference of `reference`, the `[cluster] belmont` a declaration
/// names, which the cluster's flake names as its `belmont`: the reference at this belmont's
/// revision, or this belmont's source in the store when it has none, each held to the source's
/// NAR hash. Refuses a belmont built outside its flake, which has none.
pub(crate) fn belmont(reference: &FlakeRef) -> Result<FlakeRef> {
    let (source, nar_hash) = SOURCE.zip(NAR_HASH).ok_or_else(|| {
        anyhow!(
            "this belmont was built outside belmont's flake, so it has no locked reference for \
             the cluster's flake; build it with `nix build {reference}#belmont`"
        )
    })?;
    Ok(locked(reference, REVISION, source, nar_hash))
}

/// Returns the locked reference: `reference` at `revision`, or the `path` reference of
/// `source` without one, held to `nar_hash`.
fn locked(reference: &FlakeRef, revision: Option<&str>, source: &str, nar_hash: &str) -> FlakeRef {
    let text = match revision {
        Some(revision) => {
            let reference = reference.to_string();
            let separator = if reference.contains('?') { '&' } else { '?' };
            format!("{reference}{separator}rev={revision}&narHash={nar_hash}")
        }
        None => format!("path:{source}?narHash={nar_hash}"),
    };
    FlakeRef::from(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-source";
    const NAR_HASH: &str = "sha256-xGE8dfzjbWHHBekBW4Vol8kArlK65oTCSG/bVNcyYDc=";

    #[test]
    fn a_revision_locks_the_reference_and_none_locks_the_source() {
        let reference = FlakeRef::from(String::from("github:something-in-reality/belmont"));
        assert_eq!(
            locked(&reference, Some("8d70653a"), SOURCE, NAR_HASH).to_string(),
            format!("github:something-in-reality/belmont?rev=8d70653a&narHash={NAR_HASH}")
        );
        let reference = FlakeRef::from(String::from("git+https://example.dev/belmont?ref=main"));
        assert_eq!(
            locked(&reference, Some("8d70653a"), SOURCE, NAR_HASH).to_string(),
            format!("git+https://example.dev/belmont?ref=main&rev=8d70653a&narHash={NAR_HASH}")
        );
        assert_eq!(
            locked(&reference, None, SOURCE, NAR_HASH).to_string(),
            format!("path:{SOURCE}?narHash={NAR_HASH}")
        );
    }
}
