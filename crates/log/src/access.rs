//! [`Access`]: who writes each topic.

use std::collections::{BTreeMap, BTreeSet};

use identity::EndpointId;

/// The log's access table: each topic, by name, with the endpoints that write it. Every endpoint
/// the log's host admits reads every topic the table names.
///
/// The table is data: the log's host derives it from its topology, and the log takes every topic
/// from it. `FromIterator` builds it from each topic with its writers.
///
/// # Examples
///
/// ```
/// use log::Access;
///
/// let host = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb".parse()?;
/// let access = Access::from_iter([("status", [host])]);
/// assert!(access.contains("status"));
/// assert!(access.writes(host, "status"));
/// assert!(!access.writes(host, "deploy"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access(BTreeMap<String, BTreeSet<EndpointId>>);

impl Access {
    /// Returns whether the table names `topic`.
    #[must_use]
    pub fn contains(&self, topic: &str) -> bool {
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

impl<T, W> FromIterator<(T, W)> for Access
where
    T: Into<String>,
    W: IntoIterator<Item = EndpointId>,
{
    /// Returns the table of each topic with its writers.
    fn from_iter<I: IntoIterator<Item = (T, W)>>(topics: I) -> Self {
        Access(
            topics
                .into_iter()
                .map(|(topic, writers)| (topic.into(), writers.into_iter().collect()))
                .collect(),
        )
    }
}
