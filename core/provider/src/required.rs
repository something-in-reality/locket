//! [`Required`]: everything a locket requires of the world, and each [`Requirement`] in it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use identity::{Id, Name};
use nix::Platform;
use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::plan::Plan;
use crate::requirements::{DomainName, Record, Requirements};

/// A table under a kind, `{ <kind> = { .. } }`: a host's `machine`.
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
    /// The Ed25519 public key of each signing key its records name, by the secret's name.
    #[serde(default)]
    pub public_keys: BTreeMap<String, [u8; 32]>,
    /// Whether it has reported on the log: `Some(true)` where the log holds a `Status` of it;
    /// `Some(false)` where the log holds none, or, for a store host, no store host answers;
    /// `None` where that is unknown.
    #[serde(default)]
    pub reported: Option<bool>,
}

/// Everything a locket requires of the world: each host's requirements and machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Required {
    /// The locket.
    pub locket: Locket,
    /// Its hosts, by name.
    pub hosts: BTreeMap<Name, Host>,
}

impl Required {
    /// Returns every requirement, in order.
    pub fn iter(&self) -> impl Iterator<Item = Requirement> + '_ {
        (self.hosts.iter()).flat_map(|(name, host)| requirements(name, &host.requirements))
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

/// The requirements of `requirements`, of `host`.
fn requirements<'a>(
    host: &'a Name,
    requirements: &'a Requirements,
) -> impl Iterator<Item = Requirement> + 'a {
    let names = requirements
        .names
        .iter()
        .map(move |name| Requirement::Name {
            host: host.clone(),
            name: name.clone(),
        });
    let records = requirements
        .records
        .iter()
        .map(move |record| Requirement::Record {
            host: host.clone(),
            record: record.clone(),
        });
    let ports = (!requirements.ports.is_empty()).then(|| Requirement::Ports { host: host.clone() });
    let buckets = requirements
        .buckets
        .keys()
        .map(move |name| Requirement::Bucket {
            host: host.clone(),
            name: name.clone(),
        });
    names.chain(records).chain(ports).chain(buckets)
}

/// One thing a host of the locket requires, which a [`Plan`] says it satisfies.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Requirement {
    /// A name that resolves to the host.
    Name {
        /// The host.
        host: Name,
        /// The name.
        name: DomainName,
    },
    /// A DNS record.
    Record {
        /// The host.
        host: Name,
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
        host: Name,
        /// The bucket's name.
        name: Name,
    },
}

impl fmt::Display for Requirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Requirement::Name { host, name } => write!(f, "name `{name}` of `{host}`"),
            Requirement::Record { host, record } => write!(f, "record `{record}` of `{host}`"),
            Requirement::Ports { host } => write!(f, "ports of `{host}`"),
            Requirement::Bucket { host, name } => write!(f, "bucket `{name}` of `{host}`"),
        }
    }
}
