//! A project's file, `accounts/google-cloud/<project>.toml`.

use std::str::FromStr;

use locket::schema::{Error, Result};
use serde::Deserialize;

use crate::budget::Budget;

/// A project's file, `accounts/google-cloud/<project>.toml`: where the buckets of hosts' services
/// are created, and the project's budget.
///
/// ```toml
/// buckets = { location = "australia-southeast1", storage-class = "NEARLINE" }
///
/// [budget]
/// amount = "20 AUD"
/// alerts = [50, 90, 100]
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct File {
    /// Where the project creates the buckets that hosts' services write, or `None` if it creates
    /// none.
    pub(crate) buckets: Option<Buckets>,
    /// The project's budget, or `None` if it has none.
    pub(crate) budget: Option<Budget>,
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

impl FromStr for File {
    type Err = Error;

    /// Parses a project's file.
    ///
    /// # Errors
    ///
    /// [`Error::Reject`] naming the part of the file that is malformed.
    fn from_str(text: &str) -> Result<File> {
        toml::from_str(text)
            .map_err(|error| Error::Reject(format!("invalid project file: {error}")))
    }
}
