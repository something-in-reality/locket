//! [`Locket`]: what the locket declares of its accounts beside their files, which each kind's
//! [`desired`](crate::engine::Kind::desired) reads.

use std::collections::{BTreeMap, BTreeSet};

use declaration::Requirements;
use declaration::dns::Records;
use identity::Name;
use p256::ecdsa::VerifyingKey;
use protocol::process::SecretName;

use crate::google_cloud;

/// A locket as its accounts read it: what marks its objects, the records its `[locket] modules`
/// state, and its hosts.
#[derive(Debug, Clone)]
pub struct Locket {
    /// The locket's name, its id, which marks what it makes, and its chain's other lockets' ids.
    pub owner: google_cloud::Locket,
    /// The records the `locket.dns` of its `[locket] modules` states.
    pub records: Records,
    /// Its hosts, by name.
    pub hosts: BTreeMap<Name, Host>,
}

/// A host as its locket's accounts read it.
#[derive(Debug, Clone, Default)]
pub struct Host {
    /// What its system requires of the accounts.
    pub requirements: Requirements,
    /// Its instance, when it is a cloud host.
    pub cloud: Option<google_cloud::Host>,
    /// The public key of each signing key its DKIM records name, by the key's name.
    pub dkim: BTreeMap<SecretName, [u8; 32]>,
    /// The public key of its P-256 key of each bucket it writes to, by the bucket's name, which
    /// the bucket's provider verifies its tokens with.
    pub buckets: BTreeMap<Name, VerifyingKey>,
}

impl Locket {
    /// Returns the cloud hosts of `project`.
    pub(crate) fn cloud(&self, project: &str) -> impl Iterator<Item = &google_cloud::Host> {
        (self.hosts.values())
            .filter_map(|host| host.cloud.as_ref())
            .filter(move |host| host.project == project)
    }

    /// Returns the projects the locket's cloud hosts run in.
    #[must_use]
    pub fn projects(&self) -> BTreeSet<&str> {
        (self.hosts.values())
            .filter_map(|host| host.cloud.as_ref())
            .map(|host| host.project.as_str())
            .collect()
    }
}
