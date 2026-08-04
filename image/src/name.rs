//! What an image is called: the host it was assembled for, and its content.
//! The host half makes a listing readable at a glance; the content half makes
//! the same bytes stored twice one artifact, so nothing has to remember which
//! image a machine came from.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::Path;

use anyhow::{Context, Result, bail};
use sha2::{Digest as _, Sha256};

/// The prefix every image name carries, so a name is a legal identifier
/// wherever one is stored and palm's images are its own.
const PREFIX: &str = "belmont";

/// The widest a name may be: the tightest shape any store imposes, and the
/// one a GCE resource takes.
const WIDEST: usize = 63;

/// How much of the hash the name carries. The cluster and host already
/// separate one machine's images from another's, so this distinguishes a
/// host's images from each other — 64 bits of content, and the rest of the
/// budget left to the names an operator reads.
const NAMED: usize = 8;

/// An assembled image's SHA-256.
#[derive(Clone, PartialEq, Eq)]
pub struct Digest([u8; 32]);

impl Digest {
    /// Hash the file at `path`: the artifact exactly as it is written to a
    /// device or uploaded.
    pub fn of(path: &Path) -> Result<Self> {
        let mut file =
            File::open(path).with_context(|| format!("reading back {}", path.display()))?;
        let mut hash = Sha256::new();
        io::copy(&mut file, &mut hash).with_context(|| format!("hashing {}", path.display()))?;
        Ok(Digest(hash.finalize().into()))
    }

    /// The name an image of these bytes, assembled for `cluster`/`host`, is
    /// called wherever it is stored.
    pub fn name(&self, cluster: &str, host: &str) -> Result<String> {
        let name = format!(
            "{PREFIX}-{cluster}-{host}-{}",
            hex::encode(&self.0[..NAMED])
        );
        if name.len() > WIDEST {
            bail!(
                "the image would be named `{name}`, past the {WIDEST} characters a store allows \
                 — shorten `{cluster}` and `{host}` in cluster.toml to {} together",
                WIDEST - (name.len() - cluster.len() - host.len())
            );
        }
        Ok(name)
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn digest(bytes: &[u8]) -> Digest {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(bytes).unwrap();
        Digest::of(file.path()).unwrap()
    }

    /// The shape every store an image lands in will take: a lower-case token,
    /// opening with a letter, inside 63 characters.
    #[test]
    fn a_name_is_an_identifier_anywhere() {
        let name = digest(b"an image").name("dev", "cloud-1").unwrap();
        assert!(name.starts_with(|c: char| c.is_ascii_lowercase()), "{name}");
        assert!(
            name.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{name}"
        );
        assert!(name.len() <= WIDEST, "{name}");
    }

    /// The host is in the name, so a listing says which machine each image
    /// was assembled for.
    #[test]
    fn the_host_is_in_the_name() {
        let name = digest(b"an image").name("dev", "cloud-1").unwrap();
        assert!(name.starts_with("belmont-dev-cloud-1-"), "{name}");
    }

    #[test]
    fn the_bytes_decide_the_rest_of_the_name() {
        let name = |bytes: &[u8]| digest(bytes).name("dev", "cloud-1").unwrap();
        assert_eq!(name(b"an image"), name(b"an image"));
        assert_ne!(name(b"an image"), name(b"another"));
    }

    /// A cluster and host wide enough to overflow the budget are refused by
    /// name, rather than truncated into a name that collides.
    #[test]
    fn a_name_too_wide_to_store_is_refused() {
        let long = "a".repeat(40);
        assert!(digest(b"an image").name(&long, "cloud-1").is_err());
    }

    /// SHA-256, so a name can be checked against the artifact it names by
    /// anything that can hash a file.
    #[test]
    fn the_hash_is_the_one_every_tool_computes() {
        assert_eq!(
            format!("{:?}", digest(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
