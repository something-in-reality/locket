//! [`HostFile`]: a host's host file, which the host's system installs.

use std::str::FromStr;

use identity::RelayUrl;
use schema::{Hostname, Name};
use serde::Deserialize;

use crate::Error;
use crate::files::relay;

/// A host's host file: the locket's name, the host's, and the locket's relay, the
/// public half of the host's credential. The host's system installs it at [`HostFile::PATH`],
/// where the command reads it on a machine that holds none of the locket's files.
///
/// ```toml
/// locket = "home"
/// host   = "laptop"
/// relay  = "relay.example.org"  # where the locket states one
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFile {
    /// The locket's name, by which its key derives.
    pub locket: Name,
    /// The host's name.
    pub host: Name,
    /// The relay every host's endpoint uses beside iroh's; `None` for iroh's alone.
    pub relay: Option<RelayUrl>,
}

impl HostFile {
    /// The path a host's system installs its host file at.
    pub const PATH: &'static str = "/etc/locket/host.toml";
}

/// A host file as TOML states it.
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
    /// Returns [`Error::Syntax`] for text that is not TOML, and [`Error::Value`] for a key the
    /// host file does not know or a value its grammar refuses, the relay's a DNS name.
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
