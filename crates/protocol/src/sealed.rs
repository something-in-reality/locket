//! A generation's sealed placements: the agreement between the composition
//! that writes them into a closure (`build/nix/compose.nix`,
//! `bin/host/nixos/nix`) and the daemon that opens them (`belmont-nixos`).
//! [`Machine::sealed`] names the document inside a toplevel, and every closure
//! belmont composes carries one.
//!
//! A record is `lock::spec::File`'s own rendering with the two keys the
//! composition adds: where the plaintext lands, and where the ciphertext sits
//! in the store. The lock states the rest of the placement grammar, so nothing
//! here restates it.
//!
//! [`Machine::sealed`]: crate::Machine::sealed

use std::path::PathBuf;

use serde::{Deserialize, Deserializer, de};

/// One sealed placement a generation carries.
///
/// The daemon opens `envelope` under the host's own key with `src` as
/// associated data, and writes the plaintext at `opened`, owned by
/// `owner`:`group` at `mode`. The keys a composition renders that this reader
/// does not name are the composition's own.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Sealed {
    /// Where the plaintext lands, absolute: the destination the placement
    /// states, below the directory it links through.
    pub opened: PathBuf,
    /// The data repo path the envelope authenticates, which is the associated
    /// data the seal was made with.
    pub src: String,
    /// The user the plaintext belongs to.
    pub owner: String,
    /// The group the plaintext belongs to.
    pub group: String,
    /// The mode the plaintext lands at, as the placement grammar writes it.
    #[serde(deserialize_with = "octal")]
    pub mode: u32,
    /// The sealed bytes, in the store.
    pub envelope: PathBuf,
}

/// Reads a mode as the placement grammar writes it: octal, in a string.
fn octal<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let text = String::deserialize(d)?;
    u32::from_str_radix(&text, 8)
        .map_err(|_| de::Error::invalid_value(de::Unexpected::Str(&text), &"an octal file mode"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_reads_the_composition_writes() {
        let sealed: Vec<Sealed> = serde_json::from_str(
            r#"[{
                "src": "users/dyl/home/.netrc.secret",
                "path": "/home/dyl/.netrc",
                "owner": "dyl",
                "group": "users",
                "blob": "blake3-00",
                "mode": "0600",
                "opened": "/run/belmont-secrets/home/dyl/.netrc",
                "envelope": "/nix/store/aaaa-source"
            }]"#,
        )
        .expect("the composition's record");
        assert_eq!(
            sealed,
            [Sealed {
                opened: "/run/belmont-secrets/home/dyl/.netrc".into(),
                src: "users/dyl/home/.netrc.secret".into(),
                owner: "dyl".into(),
                group: "users".into(),
                mode: 0o600,
                envelope: "/nix/store/aaaa-source".into(),
            }]
        );
    }

    #[test]
    fn mode_that_is_no_octal_is_refused() {
        let err = serde_json::from_str::<Sealed>(
            r#"{"opened":"/x","src":"a","owner":"root","group":"root","mode":"rw-","envelope":"/y"}"#,
        )
        .expect_err("a mode that is no octal");
        assert!(err.to_string().contains("octal file mode"), "{err}");
    }
}
