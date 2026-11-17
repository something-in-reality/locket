//! [`Access`]: who writes each topic.

use std::collections::{BTreeMap, BTreeSet};

use identity::EndpointId;

/// The log's writer table: each topic, by name, with the endpoints that write it. A name ending in
/// `/` is a prefix, and its writers write every topic it begins: `app/status/` names the writers
/// of `app/status/checks`. Every endpoint the log's host admits reads every topic.
///
/// The table is data: the log's host derives it from the cluster's topology, and replaces it with
/// [`Server::set_access`](crate::server::Server::set_access). `FromIterator` builds it from each
/// topic or prefix with its writers.
///
/// # Examples
///
/// ```
/// use log::Access;
///
/// let host = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb".parse()?;
/// let access = Access::from_iter([("status", [host]), ("app/status/", [host])]);
/// assert!(access.writes(host, "status"));
/// assert!(access.writes(host, "app/status/checks"));
/// assert!(!access.writes(host, "deploy"));
/// assert!(!access.writes(host, "app/other/checks"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access(BTreeMap<String, BTreeSet<EndpointId>>);

impl Access {
    /// Returns whether `endpoint` writes `topic`: it is among the writers of the topic, or of a
    /// prefix the topic begins with.
    #[must_use]
    pub fn writes(&self, endpoint: EndpointId, topic: &str) -> bool {
        self.0.iter().any(|(name, writers)| {
            let names = name == topic || (name.ends_with('/') && topic.starts_with(name.as_str()));
            names && writers.contains(&endpoint)
        })
    }
}

impl<T, W> FromIterator<(T, W)> for Access
where
    T: Into<String>,
    W: IntoIterator<Item = EndpointId>,
{
    /// Returns the table of each topic or prefix with its writers. Writers named twice for one
    /// name are joined.
    fn from_iter<I: IntoIterator<Item = (T, W)>>(topics: I) -> Self {
        let mut access = BTreeMap::<String, BTreeSet<EndpointId>>::new();
        for (topic, writers) in topics {
            access.entry(topic.into()).or_default().extend(writers);
        }
        Access(access)
    }
}
