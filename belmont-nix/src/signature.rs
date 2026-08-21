//! A narinfo's `Sig` line.

use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::error::{Error, Result};

/// A detached signature over a store path's fingerprint: the name of the key
/// that made it, and the signature.
///
/// Nothing here verifies one. belmont deleted nix signing, and a signature is
/// carried through from the substituter that supplied it, so a host reading
/// belmont's cache sees what the upstream cache wrote.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Signature {
    name: String,
    bytes: Box<[u8]>,
}

impl Signature {
    /// Returns the name of the key that signed.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the signature itself.
    ///
    /// Its length is the signing algorithm's, which is the verifier's business
    /// and never this crate's.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl FromStr for Signature {
    type Err = Error;

    /// The name runs to the first colon, and the rest is the signature. A name
    /// is held to printable characters with no space in them, so a signature
    /// off a foreign cache spells one narinfo line and never two, and the
    /// base64 is held to its canonical form, so a signature renders back
    /// exactly as it arrived.
    fn from_str(text: &str) -> Result<Self> {
        let expected = "a signature, as `<key name>:<base64>`";
        let (name, signature) = text
            .split_once(':')
            .filter(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_graphic()))
            .ok_or_else(|| Error::value(expected, text))?;
        Ok(Signature {
            name: name.to_owned(),
            bytes: STANDARD
                .decode(signature)
                .map_err(|_| Error::value(expected, text))?
                .into(),
        })
    }
}

impl fmt::Display for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.name, STANDARD.encode(&self.bytes))
    }
}

impl<'de> serde::Deserialize<'de> for Signature {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::from_text(deserializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_round_trips_as_the_cache_wrote_it() {
        let text = "cache.nixos.org-1:oYUa4q6KFQIG9lAf9RNegkb2vz+usNz6gv2tXboPpSBetyGo4ZBnndbIRWfqpr8LcncoVb+oupA5kfh2D/NXBg==";
        let signature: Signature = text.parse().expect("a signature");
        assert_eq!(signature.name(), "cache.nixos.org-1");
        assert_eq!(signature.as_bytes().len(), 64);
        assert_eq!(signature.to_string(), text);
    }

    // A name that spelled a newline or a space would spell a second narinfo
    // line, so a foreign cache cannot write one through belmont's.
    #[test]
    fn a_name_spells_one_narinfo_line() {
        for wrong in [
            "",
            "no-colon",
            ":oYUa4q6KFQIG9lAf9RNegkb2vz+usNz6gv2tXboPpSBetyGo4ZBnndbIRWfqpr8LcncoVb+oupA5kfh2D/NXBg==",
            "with space:c2ln",
            "with\nnewline:c2ln",
            "name:not base64",
            "name:c2l",
        ] {
            assert!(wrong.parse::<Signature>().is_err(), "{wrong}");
        }
    }
}
