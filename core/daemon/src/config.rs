//! [`Config`]: what a host's system states for its daemon, the file `--config` names.

use std::path::Path;

use anyhow::{Context as _, Result};
use identity::{Sealed, UserName};
use serde::{Deserialize, Serialize};

use crate::secrets::Opened;

/// What a host's system states for its daemon: the users ssh logs in, on the first store host the
/// log's seed sealed for it, and on a Mac the secrets the daemon opens itself.
///
/// # Examples
///
/// ```
/// use daemon::Config;
///
/// let config: Config = toml::from_str("users = [\"dyl\"]\n")?;
/// assert!(config.log.is_none());
/// # Ok::<(), toml::de::Error>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The users ssh logs in.
    #[serde(default)]
    pub users: Vec<UserName>,
    /// The log's seed, sealed for this host, which the first store host's system carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<Sealed>,
    /// The secrets the daemon opens at its start, where its platform names a link for them
    /// ([`Platform::secrets`](crate::Platform::secrets)).
    #[serde(default, skip_serializing_if = "is_empty")]
    pub opened: Opened,
}

/// Returns whether `opened` names no secret and no unit.
fn is_empty(opened: &Opened) -> bool {
    *opened == Opened::default()
}

impl Config {
    /// Reads the configuration in the TOML file at `path`.
    ///
    /// # Errors
    ///
    /// The file failing to read or parse.
    pub fn read(path: &Path) -> Result<Config> {
        let text = fs_err::read_to_string(path)?;
        toml::from_str(&text)
            .with_context(|| format!("failed to read the configuration `{}`", path.display()))
    }
}
