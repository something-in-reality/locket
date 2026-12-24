//! A project's own resource.

use serde::Deserialize;

/// Where the buckets of hosts' services are made, the resource `buckets`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Buckets {
    /// A region or a multi-region, as Cloud Storage names it.
    pub(crate) location: String,
    /// `STANDARD` if there is none.
    pub(crate) storage_class: Option<String>,
}
