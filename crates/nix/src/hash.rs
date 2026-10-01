//! The hashes nix writes: the digest of bytes, in every spelling nix has for
//! one, and the content address a fixed-output path carries.

use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::error::{Error, Result};

/// A hash nix wrote, algorithm and bytes, whatever spelling it arrived in.
///
/// nix writes a hash four ways — SRI (`sha256-<base64>`), and the algorithm
/// prefixed to base32, base16 or base64 by a colon — and this parses all four.
/// [`Display`](fmt::Display) is SRI, which is what nix's own `path-info` writes
/// and what belmont's binary cache serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NixHash {
    /// A 16-byte MD5 digest.
    Md5([u8; 16]),
    /// A 20-byte SHA-1 digest.
    Sha1([u8; 20]),
    /// A 32-byte SHA-256 digest.
    Sha256([u8; 32]),
    /// A 64-byte SHA-512 digest.
    Sha512([u8; 64]),
}

impl NixHash {
    /// Returns nix's name for the algorithm: `md5`, `sha1`, `sha256`,
    /// `sha512`.
    #[must_use]
    pub fn algorithm(&self) -> &'static str {
        match self {
            NixHash::Md5(_) => "md5",
            NixHash::Sha1(_) => "sha1",
            NixHash::Sha256(_) => "sha256",
            NixHash::Sha512(_) => "sha512",
        }
    }

    /// Returns the digest itself.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            NixHash::Md5(bytes) => bytes,
            NixHash::Sha1(bytes) => bytes,
            NixHash::Sha256(bytes) => bytes,
            NixHash::Sha512(bytes) => bytes,
        }
    }

    /// Returns `<algorithm>:<nixbase32>`, which is how a `CA` line spells a
    /// hash.
    pub(crate) fn nix32(&self) -> String {
        format!("{}:{}", self.algorithm(), base32(self.as_bytes()))
    }

    /// Returns the hash `digest` is under `algorithm`, whatever encoding it
    /// arrived in.
    fn decode(algorithm: &str, digest: &str) -> Option<Self> {
        Some(match algorithm {
            "md5" => NixHash::Md5(bytes(digest)?),
            "sha1" => NixHash::Sha1(bytes(digest)?),
            "sha256" => NixHash::Sha256(bytes(digest)?),
            "sha512" => NixHash::Sha512(bytes(digest)?),
            _ => return None,
        })
    }
}

impl FromStr for NixHash {
    type Err = Error;

    /// Reads any of nix's four spellings. SRI separates the algorithm with a
    /// dash and the rest with a colon, so the separator decides nothing
    /// beyond where the algorithm ends.
    fn from_str(text: &str) -> Result<Self> {
        text.split_once([':', '-'])
            .and_then(|(algorithm, digest)| NixHash::decode(algorithm, digest))
            .ok_or_else(|| Error::value("a nix hash, as `<algorithm>-` or `<algorithm>:`", text))
    }
}

impl fmt::Display for NixHash {
    /// Writes SRI: the algorithm, a dash, and standard base64 with padding.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}-{}",
            self.algorithm(),
            STANDARD.encode(self.as_bytes())
        )
    }
}

/// The content address of a fixed-output store path: nix's `CA` line.
///
/// The three ingestion methods nix spells, each carrying the hash of what was
/// ingested. Nothing here derives a store path from one; it is carried through
/// from the substituter that supplied it, in nix's own spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CaHash {
    /// `text:` — the bytes of one file, hashed flat, referring to store paths.
    Text(NixHash),
    /// `fixed:` — one file, hashed flat.
    Flat(NixHash),
    /// `fixed:r:` — a tree, hashed as its NAR.
    Recursive(NixHash),
}

impl CaHash {
    /// Returns the hash of what was ingested.
    #[must_use]
    pub fn hash(&self) -> &NixHash {
        match self {
            CaHash::Text(hash) | CaHash::Flat(hash) | CaHash::Recursive(hash) => hash,
        }
    }

    /// Returns the prefix nix writes the method as, the trailing colon
    /// included.
    fn prefix(&self) -> &'static str {
        match self {
            CaHash::Text(_) => "text:",
            CaHash::Flat(_) => "fixed:",
            CaHash::Recursive(_) => "fixed:r:",
        }
    }
}

impl FromStr for CaHash {
    type Err = Error;

    /// `fixed:r:` is read before `fixed:`, so the recursive prefix is never
    /// read as a flat one carrying an `r:` algorithm.
    fn from_str(text: &str) -> Result<Self> {
        let expected = "a content address, as `text:`, `fixed:` or `fixed:r:` and a hash";
        for method in [
            CaHash::Recursive as fn(NixHash) -> CaHash,
            CaHash::Flat,
            CaHash::Text,
        ] {
            // The variant is its own prefix, so the prefix a parse strips and
            // the prefix a render writes cannot drift apart.
            let prefix = method(NixHash::Sha256([0; 32])).prefix();
            if let Some(digest) = text.strip_prefix(prefix) {
                return Ok(method(digest.parse()?));
            }
        }
        Err(Error::value(expected, text))
    }
}

impl fmt::Display for CaHash {
    /// Writes nix's own rendering: the method prefix and the hash in base32.
    /// nix reads the algorithm on this line up to a colon, so SRI does not
    /// belong here.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.prefix(), self.hash().nix32())
    }
}

/// Returns `bytes` in nix's base32: nix's alphabet, least significant digit
/// first.
pub(crate) fn base32(bytes: &[u8]) -> String {
    nix_base32::to_nix_base32(bytes)
}

/// Returns `text` decoded to exactly `N` bytes, in whichever of nix's three
/// encodings has that length.
///
/// The length decides the encoding, which is how nix reads an unprefixed
/// digest too. Reading it first is also what holds the base32 decoder inside
/// its own bounds.
pub(crate) fn bytes<const N: usize>(text: &str) -> Option<[u8; N]> {
    let decoded = match text.len() {
        len if len == (N * 8).div_ceil(5) => nix_base32::from_nix_base32(text)?,
        len if len == N * 2 => hex::decode(text).ok()?,
        len if len == N.div_ceil(3) * 4 => STANDARD.decode(text).ok()?,
        _ => return None,
    };
    decoded.try_into().ok()
}

impl serde::Serialize for NixHash {
    /// Writes SRI, as [`Display`](fmt::Display) does.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for NixHash {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::from_text(deserializer)
    }
}

impl<'de> serde::Deserialize<'de> for CaHash {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::from_text(deserializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The four spellings nix writes for one hash, taken from a real
    // `path-info` answer and its `CA` line beside it. The spelling is not the
    // value: all four parse to the same bytes and render as one.
    #[test]
    fn one_hash_is_read_from_every_spelling_nix_writes() {
        let sri = "sha256-ue+ocJI/gv/z06haU+sD3AQZfuytDKwYQge6yXLNH0g=";
        let hash: NixHash = sri.parse().expect("a hash");
        for spelling in [
            sri,
            "sha256:ue+ocJI/gv/z06haU+sD3AQZfuytDKwYQge6yXLNH0g=",
            "sha256:0j0zrmrckfh788caq35dxiz1j16w0gmm6nm8sgrzz0izj9qaivxr",
            "sha256:b9efa870923f82fff3d3a85a53eb03dc04197eecad0cac184207bac972cd1f48",
            "sha256-b9efa870923f82fff3d3a85a53eb03dc04197eecad0cac184207bac972cd1f48",
        ] {
            assert_eq!(
                spelling.parse::<NixHash>().expect(spelling),
                hash,
                "{spelling}"
            );
        }
        assert_eq!(hash.to_string(), sri);
        assert_eq!(hash.algorithm(), "sha256");
        assert_eq!(hash.as_bytes().len(), 32);
        // The base32 is `nix hash convert --to nix32`'s own answer for it.
        assert_eq!(
            hash.nix32(),
            "sha256:0j0zrmrckfh788caq35dxiz1j16w0gmm6nm8sgrzz0izj9qaivxr"
        );
    }

    #[test]
    fn every_algorithm_nix_names_is_read() {
        for (algorithm, bytes) in [("md5", 16), ("sha1", 20), ("sha256", 32), ("sha512", 64)] {
            let text = format!("{algorithm}:{}", "ab".repeat(bytes));
            let hash: NixHash = text.parse().expect(&text);
            assert_eq!(hash.algorithm(), algorithm);
            assert_eq!(hash.as_bytes(), vec![0xab; bytes]);
            assert_eq!(
                hash.to_string().parse::<NixHash>().expect("round trip"),
                hash
            );
        }
    }

    #[test]
    fn text_that_is_no_hash_is_refused() {
        for wrong in [
            "",
            "sha256",
            "sha256-",
            "sha257-ue+ocJI/gv/z06haU+sD3AQZfuytDKwYQge6yXLNH0g=",
            // Twenty bytes under an algorithm that is thirty-two.
            "sha256-1f74d74729abdc08f4f84e8f7f8c808c8ed92ee5",
            "sha256-ue+ocJI/gv/z06haU+sD3AQZfuytDKwYQge6yXLNH0g",
        ] {
            let err = wrong.parse::<NixHash>().expect_err(wrong).to_string();
            assert!(err.contains("a nix hash"), "{err}");
        }
    }

    // nix reads the algorithm on a `CA` line up to a colon, so the hash there
    // is base32 and never SRI.
    #[test]
    fn a_content_address_renders_as_nix_writes_one() {
        let text = "fixed:r:sha256:0j0zrmrckfh788caq35dxiz1j16w0gmm6nm8sgrzz0izj9qaivxr";
        let ca: CaHash = text.parse().expect("a content address");
        assert!(matches!(ca, CaHash::Recursive(_)));
        assert_eq!(ca.to_string(), text);
        assert_eq!(
            ca.hash().to_string(),
            "sha256-ue+ocJI/gv/z06haU+sD3AQZfuytDKwYQge6yXLNH0g="
        );
        // Each method round trips through its own prefix, and a hash spelled
        // some other way renders as the one nix writes on this line.
        for (spelling, rendered) in [
            (
                "fixed:sha1:1f74d74729abdc08f4f84e8f7f8c808c8ed92ee5",
                "fixed:sha1:wlpdk3lch267z3sfz3s0ip5b553xfx0z",
            ),
            (
                "text:sha256:0j0zrmrckfh788caq35dxiz1j16w0gmm6nm8sgrzz0izj9qaivxr",
                "text:sha256:0j0zrmrckfh788caq35dxiz1j16w0gmm6nm8sgrzz0izj9qaivxr",
            ),
        ] {
            let ca: CaHash = spelling.parse().expect(spelling);
            assert_eq!(ca.to_string(), rendered);
            assert_eq!(rendered.parse::<CaHash>().expect(rendered), ca);
        }
        for wrong in [
            "",
            "sha256:0j0zrmrckfh788caq35dxiz1j16w0gmm6nm8sgrzz0izj9qaivxr",
            "fixed:",
        ] {
            assert!(wrong.parse::<CaHash>().is_err(), "{wrong}");
        }
    }
}
