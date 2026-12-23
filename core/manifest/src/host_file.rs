//! [`HostFile`]: a host's host file, which the host's system installs.

use std::str::FromStr;

use identity::RelayUrl;
use schema::{Hostname, Name};
use serde::{Deserialize, Deserializer};

use crate::Error;

/// A host's host file: the locket's name, the host's name, and the locket's relay.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostFile {
    pub locket: Name,
    pub host: Name,
    /// The relay that every host's endpoint uses in addition to iroh's, or `None` to use only
    /// iroh's.
    #[serde(default, deserialize_with = "relay")]
    pub relay: Option<RelayUrl>,
}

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

    fn from_str(text: &str) -> Result<HostFile, Error> {
        crate::parse(text, HostFile::PATH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_file_is_read_and_has_no_other_key() {
        let text = "locket = \"home\"\nhost = \"vm\"\nrelay = \"relay.example.org\"\n";
        let file: HostFile = text.parse().expect("a host file");
        let relay = file.relay.map(|relay| relay.to_string());
        assert_eq!(relay.as_deref(), Some("https://relay.example.org/"));
        assert!(
            format!("{text}colour = \"blue\"\n")
                .parse::<HostFile>()
                .is_err()
        );
    }
}
