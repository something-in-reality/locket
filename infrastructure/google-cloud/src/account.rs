//! A project's settings, `accounts.google-cloud.<project>`.

use serde::Deserialize;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Settings {
    /// Where the buckets of hosts' services are made, or `None` if none may be.
    pub(crate) buckets: Option<Buckets>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Buckets {
    /// A region or a multi-region, as Cloud Storage names it.
    pub(crate) location: String,
    /// `STANDARD` if there is none.
    pub(crate) storage_class: Option<String>,
}
