//! [`Access`]: who the log admits, and who writes each topic.

use std::collections::{BTreeMap, BTreeSet};

use identity::EndpointId;
use serde::{Deserialize, Serialize};

/// The log's access table: the members and the cluster endpoint it admits, and each topic with
/// the endpoints that write it. Every admitted endpoint reads every topic, and the log closes the
/// connection of every other endpoint.
///
/// The table is data: belmont resolves it from the cluster's lock, and the log takes every topic
/// from it. Its serde form is the log service's input.
///
/// # Examples
///
/// ```
/// use log::Access;
///
/// let access: Access = toml::from_str(
///     r#"
///     members = ["fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"]
///     cluster = "5f2d4837badfea62cebd55a4acdf3707868e8f20c058dbcf44707a0d3366c3ae"
///
///     [topics.status]
///     writers = ["fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"]
///     "#,
/// )?;
/// let host = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb".parse()?;
/// assert!(access.admits(host));
/// assert!(access.writes(host, "status"));
/// assert!(!access.writes(host, "deploy"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    /// The cluster's members: every host's and every service's endpoint.
    pub members: BTreeSet<EndpointId>,
    /// The cluster's endpoint, the operator's.
    pub cluster: EndpointId,
    /// Each topic, by name.
    pub topics: BTreeMap<String, Topic>,
}

/// A topic as the access table states it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Topic {
    /// The endpoints that write the topic.
    pub writers: BTreeSet<EndpointId>,
}

impl Access {
    /// Returns whether the log admits `endpoint`: a member, or the cluster's endpoint.
    #[must_use]
    pub fn admits(&self, endpoint: EndpointId) -> bool {
        endpoint == self.cluster || self.members.contains(&endpoint)
    }

    /// Returns whether `endpoint` writes `topic`: it is among the topic's writers.
    #[must_use]
    pub fn writes(&self, endpoint: EndpointId, topic: &str) -> bool {
        self.topics
            .get(topic)
            .is_some_and(|topic| topic.writers.contains(&endpoint))
    }
}
