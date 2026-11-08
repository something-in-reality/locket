//! [`Access`]: who writes each topic.

use std::collections::{BTreeMap, BTreeSet};

use identity::EndpointId;
use serde::{Deserialize, Serialize};

/// The log's access table: each topic, by name, with the endpoints that write it. Every endpoint
/// the log's host admits reads every topic.
///
/// The table is data: belmont resolves it from the cluster's lock, and the log takes every topic
/// from it. Its serde form is the table the log's host reads.
///
/// # Examples
///
/// ```
/// use log::Access;
///
/// let access: Access = toml::from_str(
///     r#"
///     status = ["fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"]
///     "#,
/// )?;
/// let host = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb".parse()?;
/// assert!(access.writes(host, "status"));
/// assert!(!access.writes(host, "deploy"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Access(pub BTreeMap<String, BTreeSet<EndpointId>>);

impl Access {
    /// Returns whether `topic` is one of the log's.
    #[must_use]
    pub fn holds(&self, topic: &str) -> bool {
        self.0.contains_key(topic)
    }

    /// Returns whether `endpoint` writes `topic`: it is among the topic's writers.
    #[must_use]
    pub fn writes(&self, endpoint: EndpointId, topic: &str) -> bool {
        self.0
            .get(topic)
            .is_some_and(|writers| writers.contains(&endpoint))
    }
}
