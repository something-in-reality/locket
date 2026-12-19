//! [`HostFile`]: a host's host file, which the host's system installs.

use std::str::FromStr;

use identity::RelayUrl;
use schema::{Hostname, Name};
use serde::{Deserialize, Deserializer};

use crate::Error;

/// A host's host file: the locket's name, the host's name, and the locket's relay. The host's
/// system installs it at [`HostFile::PATH`], where the command reads it on a machine that has
/// none of the locket's files.
///
/// ```toml
/// locket = "home"
/// host   = "laptop"
/// relay  = "relay.example.org"  # if the locket configures one
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostFile {
    /// The locket's name, from which its key is derived.
    pub locket: Name,
    /// The host's name.
    pub host: Name,
    /// The relay that every host's endpoint uses in addition to iroh's, or `None` to use only
    /// iroh's. The file names it by its hostname.
    #[serde(default, deserialize_with = "relay")]
    pub relay: Option<RelayUrl>,
}

/// Reads the relay served at a hostname, or none.
fn relay<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<RelayUrl>, D::Error> {
    let hostname = Option::<Hostname>::deserialize(deserializer)?;
    Ok(hostname.as_ref().map(crate::locket::relay))
}

impl HostFile {
    /// The path at which a host's system installs its host file.
    pub const PATH: &'static str = "/etc/locket/host.toml";
}

impl FromStr for HostFile {
    type Err = Error;

    /// Parses a host file's TOML.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Syntax`] for text that is not TOML, and [`Error::Value`] for an unknown
    /// key or a value its grammar rejects. The relay's value must be a DNS name.
    fn from_str(text: &str) -> Result<HostFile, Error> {
        crate::parse(text, HostFile::PATH)
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn a_host_file_refuses_unknown_keys() {
        let read = "locket = \"fixture\"\nhost = \"mac\"\n".parse::<HostFile>();
        let file = HostFile {
            locket: FIXTURE,
            host: MAC,
            relay: None,
        };
        assert_eq!(read.expect("a host file"), file);
        let refused =
            "locket = \"fixture\"\nhost = \"mac\"\ncolour = \"blue\"\n".parse::<HostFile>();
        assert_matches!(refused, Err(Error::Value { key, .. }) if key == "colour");
    }
}
