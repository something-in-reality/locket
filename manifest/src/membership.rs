//! [`Membership`]: a host's membership of its locket, which the host's system installs.

use std::str::FromStr;

use identity::RelayUrl;
use schema::Name;
use serde::Deserialize;

use crate::Error;
use crate::files::relay;

/// A host's membership of its locket: the locket's name, the host's, and the locket's relay, the
/// public half of the host's credential. The host's system installs it at [`Membership::PATH`],
/// where the command reads it on a machine that holds none of the locket's files.
///
/// ```toml
/// locket = "home"
/// host   = "laptop"
/// relay  = "relay.example.org"  # where the locket states one
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Membership {
    /// The locket's name, by which its key derives.
    pub locket: Name,
    /// The host's name.
    pub host: Name,
    /// The relay every host's endpoint uses beside iroh's; `None` for iroh's alone.
    pub relay: Option<RelayUrl>,
}

impl Membership {
    /// The path a host's system installs its membership at.
    pub const PATH: &'static str = "/etc/locket/membership.toml";
}

/// A membership as TOML states it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    locket: Name,
    host: Name,
    #[serde(default)]
    relay: Option<String>,
}

impl FromStr for Membership {
    type Err = Error;

    /// Parses a membership's TOML.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Syntax`] for text that is not TOML, and [`Error::Value`] for a key the
    /// membership does not know or a value its grammar refuses, the relay's a DNS name.
    fn from_str(text: &str) -> Result<Membership, Error> {
        let Stated {
            locket,
            host,
            relay: name,
        } = crate::parse(text, Membership::PATH)?;
        let relay = name
            .map(|name| relay(&name, Membership::PATH, "relay"))
            .transpose()?;
        Ok(Membership {
            locket,
            host,
            relay,
        })
    }
}
