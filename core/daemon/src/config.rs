//! [`Config`]: what a host's system states for its daemon, the file `--config` names.

use std::path::Path;

use anyhow::{Context as _, Result};
use identity::UserName;
use serde::{Deserialize, Serialize};

use crate::secrets::Opened;

/// What a host's system states for its daemon: the users ssh logs in, and what it opens: on a Mac
/// the secrets the daemon opens itself, and on both classes the store hosts the system names.
///
/// # Examples
///
/// ```
/// use daemon::Config;
///
/// let config: Config = toml::from_str("users = [\"dyl\"]\n")?;
/// assert!(config.opened.stores.is_empty());
/// # Ok::<(), toml::de::Error>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The users ssh logs in.
    #[serde(default)]
    pub users: Vec<UserName>,
    /// The secrets the daemon opens at its start, where its platform names a link for them
    /// ([`Platform::secrets`](crate::Platform::secrets)), and the store hosts the host's system
    /// names.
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
