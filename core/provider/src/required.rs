//! [`Required`]: everything a locket requires of the world, and each [`Requirement`] in it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use identity::{Id, Name};
use nix::Platform;
use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::plan::Plan;
use crate::requirements::{DomainName, Record, Requirements};

/// A table under a kind, `{ <kind> = { .. } }`: a host's `machine` or the locket's `bucket`.
///
/// The core reads the kind and hands the table to the provider or driver registered for it, whose
/// grammar the table is.
///
/// # Examples
///
/// ```
/// use provider::Table;
///
/// let table: toml::Table = toml::from_str(r#"google-cloud = { zone = "b" }"#)?;
/// let table = Table::try_from(table)?;
/// assert_eq!(table.kind, "google-cloud");
/// assert_eq!(table.value["zone"].as_str(), Some("b"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "toml::Table", into = "toml::Table")]
pub struct Table {
    /// The kind, the name a provider or driver is registered under.
    pub kind: String,
    /// The kind's table.
    pub value: toml::Table,
}

impl TryFrom<toml::Table> for Table {
    type Error = Error;

    fn try_from(table: toml::Table) -> Result<Self, Error> {
        let found = || Error::Table {
            found: toml::Value::Table(table.clone()).to_string(),
        };
        let mut entries = table.iter();
        match (entries.next(), entries.next()) {
            (Some((kind, toml::Value::Table(value))), None) => Ok(Table {
                kind: kind.clone(),
                value: value.clone(),
            }),
            _ => Err(found()),
        }
    }
}

impl From<Table> for toml::Table {
    fn from(table: Table) -> Self {
        toml::Table::from_iter([(table.kind, toml::Value::Table(table.value))])
    }
}

/// The locket, as a provider names what it makes for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Locket {
    /// Its name.
    pub name: Name,
    /// Its id, which marks what a provider makes for it.
    pub id: Id<identity::Locket>,
    /// The object storage behind its blob store, `[locket] bucket`.
    pub bucket: Option<Table>,
    /// The hosts that hold the log and the blob store, `[roles] store`, which write the bucket.
    pub store: Vec<Name>,
}

/// A host, as a provider or driver reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Host {
    /// Its name.
    pub name: Name,
    /// Its id.
    pub id: Id<identity::Host>,
    /// Its platform.
    pub system: Platform,
    /// Where its driver makes it; `None` for a machine that exists.
    pub machine: Option<Table>,
    /// What it requires.
    pub requirements: Requirements,
}

/// Everything a locket requires of the world: its own requirements, each host's, and each host's
/// machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Required {
    /// The locket.
    pub locket: Locket,
    /// What the locket requires beside its hosts.
    pub requirements: Requirements,
    /// Its hosts, by name.
    pub hosts: BTreeMap<Name, Host>,
}

impl Required {
    /// Returns every requirement, in order.
    pub fn iter(&self) -> impl Iterator<Item = Requirement> + '_ {
        let bucket = self.locket.bucket.iter().map(|_| Requirement::Store);
        let hosts = self
            .hosts
            .iter()
            .flat_map(|(name, host)| requirements(Some(name), &host.requirements));
        bucket
            .chain(requirements(None, &self.requirements))
            .chain(hosts)
    }

    /// Returns the requirements no plan of `plans` satisfies, in order.
    #[must_use]
    pub fn unmet<'a>(&self, plans: impl IntoIterator<Item = &'a Plan>) -> Vec<Requirement> {
        let met: BTreeSet<&Requirement> = plans.into_iter().flat_map(|p| &p.satisfies).collect();
        self.iter()
            .filter(|requirement| !met.contains(requirement))
            .collect()
    }
}

/// The requirements of `requirements`, of `host` or of the locket.
fn requirements<'a>(
    host: Option<&'a Name>,
    requirements: &'a Requirements,
) -> impl Iterator<Item = Requirement> + 'a {
    let owner = move || host.cloned();
    let names = requirements
        .names
        .iter()
        .map(move |name| Requirement::Name {
            host: owner(),
            name: name.clone(),
        });
    let records = requirements
        .records
        .iter()
        .map(move |record| Requirement::Record {
            host: owner(),
            record: record.clone(),
        });
    let ports = host
        .filter(|_| !requirements.ports.is_empty())
        .map(|host| Requirement::Ports { host: host.clone() });
    let buckets = requirements
        .buckets
        .keys()
        .map(move |name| Requirement::Bucket {
            host: owner(),
            name: name.clone(),
        });
    names.chain(records).chain(ports).chain(buckets)
}

/// One thing the locket requires, which a [`Plan`] says it satisfies.
///
/// `host` is the host that requires it, `None` the locket beside its hosts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Requirement {
    /// The object storage behind the blob store, `[locket] bucket`.
    Store,
    /// A name that resolves to the host.
    Name {
        /// The host.
        host: Option<Name>,
        /// The name.
        name: DomainName,
    },
    /// A DNS record.
    Record {
        /// The host.
        host: Option<Name>,
        /// The record.
        record: Record,
    },
    /// The ports the host's firewall admits, reachable from anywhere.
    Ports {
        /// The host.
        host: Name,
    },
    /// Object storage a service writes.
    Bucket {
        /// The host.
        host: Option<Name>,
        /// The bucket's name.
        name: Name,
    },
}

impl fmt::Display for Requirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let of = |f: &mut fmt::Formatter<'_>, host: &Option<Name>| match host {
            Some(host) => write!(f, " of `{host}`"),
            None => Ok(()),
        };
        match self {
            Requirement::Store => f.write_str("the locket's bucket"),
            Requirement::Name { host, name } => {
                write!(f, "name `{name}`")?;
                of(f, host)
            }
            Requirement::Record { host, record } => {
                write!(f, "record `{record}`")?;
                of(f, host)
            }
            Requirement::Ports { host } => write!(f, "ports of `{host}`"),
            Requirement::Bucket { host, name } => {
                write!(f, "bucket `{name}`")?;
                of(f, host)
            }
        }
    }
}
