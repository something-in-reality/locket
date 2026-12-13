//! [`HostFile`]: a host's host file, which the host's system installs.

use std::str::FromStr;

use identity::RelayUrl;
use schema::{Hostname, Name};
use serde::Deserialize;

use crate::Error;
use crate::files::relay;

/// A host's host file: the locket's name, the host's name, the locket's relay, and the public
/// half of the host's credential. The host's system installs it at [`HostFile::PATH`], where the
/// command reads it on a machine that has none of the locket's files.
///
/// ```toml
/// locket = "home"
/// host   = "laptop"
/// relay  = "relay.example.org"  # if the locket configures one
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFile {
    /// The locket's name, from which its key is derived.
    pub locket: Name,
    /// The host's name.
    pub host: Name,
    /// The relay that every host's endpoint uses in addition to iroh's, or `None` to use only
    /// iroh's.
    pub relay: Option<RelayUrl>,
}

impl HostFile {
    /// The path at which a host's system installs its host file.
    pub const PATH: &'static str = "/etc/locket/host.toml";
}

/// A host file as written in TOML.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    locket: Name,
    host: Name,
    #[serde(default)]
    relay: Option<Hostname>,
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
        let Stated {
            locket,
            host,
            relay: name,
        } = crate::parse(text, HostFile::PATH)?;
        let relay = name
            .map(|name| relay(&name, HostFile::PATH, "relay"))
            .transpose()?;
        Ok(HostFile {
            locket,
            host,
            relay,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn a_host_file_refuses_unknown_keys() {
        let read = "locket = \"fixture\"\nhost = \"mac\"\n".parse();
        let file = HostFile {
            locket: FIXTURE,
            host: MAC,
            relay: None,
        };
        assert_eq!(read, Ok(file));
        let refused =
            "locket = \"fixture\"\nhost = \"mac\"\ncolour = \"blue\"\n".parse::<HostFile>();
        assert_matches!(refused, Err(Error::Value { key, .. }) if key == "colour");
    }
}
