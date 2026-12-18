//! A project's settings, `accounts.google-cloud.<project>`.

use std::str::FromStr;

use locket::schema::{Error, Result};
use serde::Deserialize;

/// A project's settings, `accounts.google-cloud.<project>`: where the buckets of hosts' services
/// are created.
///
/// ```nix
/// accounts.google-cloud.acme.buckets = {
///   location = "australia-southeast1";
///   storage-class = "NEARLINE";
/// };
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Settings {
    /// Where the project creates the buckets that hosts' services write, or `None` if it creates
    /// none.
    pub(crate) buckets: Option<Buckets>,
}

/// `buckets`: the location of the buckets of hosts' services, a region or multi-region, and
/// their default storage class, both as Cloud Storage names them. The storage class is
/// `STANDARD` if none is configured.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Buckets {
    /// The buckets' location.
    pub(crate) location: String,
    /// The buckets' default storage class.
    pub(crate) storage_class: Option<String>,
}

impl FromStr for Settings {
    type Err = Error;

    /// Parses a project's settings.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] naming the part of the settings that is malformed.
    fn from_str(text: &str) -> Result<Settings> {
        serde_json::from_str(text)
            .map_err(|error| Error::Reject(format!("invalid project settings: {error}")))
    }
}
