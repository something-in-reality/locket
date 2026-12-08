//! The values of the providers' interfaces, as a native component sends and reads them.
//!
//! `locket:machine/provider`, `locket:dns/provider` and `locket:bucket/provider` each plan: read a
//! vendor's account and return the [`Change`]s that make it hold what is stated. Each then
//! applies: makes the changes a plan returned and answers an [`Outcome`] for each.
//! `locket:machine/provider` also lists the machines it made, as the account holds them, with
//! the addresses the account assigned them. Each type here
//! is laid out as its WIT type is, so its postcard is the value the kernel carries; a
//! `list<tuple<string, string>>` is a map.
//!
//! Each writes itself as a person reads it in a plan: a [`Change`] as `+`, `~` or `-` and its
//! resource. A machine's credential is never written.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::Error;
use crate::declaration::Platform;

/// One change to an account: `change` of a provider's interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change<R> {
    /// Makes a resource the account lacks.
    Create(R),
    /// Changes a resource the account holds.
    Update {
        /// The resource as the account holds it.
        from: R,
        /// The resource as stated.
        to: R,
    },
    /// Removes a resource the provider made that is not stated.
    Delete(R),
}

/// The outcome of one change: `outcome` of a provider's interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome<R> {
    /// The resource as the account now holds it.
    Made(R),
    /// The resource is removed.
    Deleted,
    /// The change failed, and why.
    Failed(String),
}

/// A host's machine: `locket:machine/provider`'s `machine`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    /// The host's name.
    pub host: String,
    /// The host's platform.
    pub platform: Platform,
    /// The provider's settings for it, as `locket.toml` states them, by name.
    pub settings: BTreeMap<String, String>,
    /// The file name of the image its disk is made from, in the provider's `images` directory.
    pub image: String,
    /// The host's credential, which leaves the process that makes the machine only inside the
    /// machine; empty in what an account holds.
    pub credential: Vec<u8>,
    /// The addresses the account assigned it; empty in what is stated.
    pub addresses: Vec<String>,
    /// The ports its firewall admits from anywhere.
    pub ports: Ports,
}

/// The ports a machine admits from anywhere, by protocol.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ports {
    /// The TCP ports.
    pub tcp: Vec<u16>,
    /// The UDP ports.
    pub udp: Vec<u16>,
}

/// The type of a DNS record: `locket:dns/provider`'s `kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Kind {
    /// `A`.
    A,
    /// `AAAA`.
    Aaaa,
    /// `CAA`.
    Caa,
    /// `CNAME`.
    Cname,
    /// `MX`.
    Mx,
    /// `NS`.
    Ns,
    /// `SRV`.
    Srv,
    /// `TLSA`.
    Tlsa,
    /// `TXT`.
    Txt,
}

/// A DNS record: `locket:dns/provider`'s `record`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Record {
    /// The record's owner name, with no trailing dot: `mail.example.org`.
    pub name: String,
    /// Its type.
    pub kind: Kind,
    /// Its data in the type's presentation format (RFC 1035 section 5.1).
    pub value: String,
}

/// A bucket of object storage: `locket:bucket/provider`'s `bucket`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bucket {
    /// Its name in the account.
    pub name: String,
    /// The provider's settings for it, by name.
    pub settings: BTreeMap<String, String>,
}

impl Kind {
    /// Each type, in the order of its WIT `enum`.
    pub const ALL: [Kind; 9] = [
        Kind::A,
        Kind::Aaaa,
        Kind::Caa,
        Kind::Cname,
        Kind::Mx,
        Kind::Ns,
        Kind::Srv,
        Kind::Tlsa,
        Kind::Txt,
    ];

    /// Returns the type's name: `A`, `AAAA`, `MX`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Kind::A => "A",
            Kind::Aaaa => "AAAA",
            Kind::Caa => "CAA",
            Kind::Cname => "CNAME",
            Kind::Mx => "MX",
            Kind::Ns => "NS",
            Kind::Srv => "SRV",
            Kind::Tlsa => "TLSA",
            Kind::Txt => "TXT",
        }
    }
}

impl fmt::Display for Kind {
    /// Writes the type's name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Kind {
    type Err = Error;

    /// Parses a type's name, as [`Kind::as_str`] writes it.
    fn from_str(s: &str) -> Result<Kind, Error> {
        Kind::ALL
            .into_iter()
            .find(|kind| kind.as_str() == s)
            .ok_or_else(|| Error::Reject(format!("unknown record type `{s}`")))
    }
}

impl<R: fmt::Display> fmt::Display for Change<R> {
    /// Writes `+` and the resource made, `~` and the resource as held and as stated, or `-` and
    /// the resource removed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Change::Create(resource) => write!(f, "+ {resource}"),
            Change::Update { from, to } => write!(f, "~ {from} -> {to}"),
            Change::Delete(resource) => write!(f, "- {resource}"),
        }
    }
}

impl<R: fmt::Display> fmt::Display for Outcome<R> {
    /// Writes `made` and the resource, `deleted`, or `failed` and why.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Made(resource) => write!(f, "made {resource}"),
            Outcome::Deleted => f.write_str("deleted"),
            Outcome::Failed(reason) => write!(f, "failed: {reason}"),
        }
    }
}

/// Writes each of `settings` as ` <name>=<value>`.
fn settings(f: &mut fmt::Formatter<'_>, settings: &BTreeMap<String, String>) -> fmt::Result {
    settings
        .iter()
        .try_for_each(|(name, value)| write!(f, " {name}={value}"))
}

/// Writes ` <protocol> <port>,<port>` where `ports` is not empty.
fn ports(f: &mut fmt::Formatter<'_>, protocol: &str, ports: &[u16]) -> fmt::Result {
    if ports.is_empty() {
        return Ok(());
    }
    let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
    write!(f, " {protocol} {}", ports.join(","))
}

impl fmt::Display for Machine {
    /// Writes the host, its platform, its settings, its ports and its addresses:
    /// `forge aarch64-linux zone=us-central1-a tcp 22,443 at 203.0.113.7`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.host, self.platform.as_str())?;
        settings(f, &self.settings)?;
        ports(f, "tcp", &self.ports.tcp)?;
        ports(f, "udp", &self.ports.udp)?;
        if !self.addresses.is_empty() {
            write!(f, " at {}", self.addresses.join(", "))?;
        }
        Ok(())
    }
}

impl fmt::Debug for Machine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Machine")
            .field("host", &self.host)
            .field("platform", &self.platform)
            .field("settings", &self.settings)
            .field("image", &self.image)
            .field("credential", &self.credential.len())
            .field("addresses", &self.addresses)
            .field("ports", &self.ports)
            .finish()
    }
}

impl fmt::Display for Record {
    /// Writes the record as a zone file's line without its TTL: `example.org MX 10 mail.example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.name, self.kind, self.value)
    }
}

impl fmt::Display for Bucket {
    /// Writes the bucket's name and its settings: `backups location=EU`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        settings(f, &self.settings)
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    fn record(name: &str, kind: Kind, value: &str) -> Record {
        Record {
            name: name.into(),
            kind,
            value: value.into(),
        }
    }

    #[test]
    fn a_kind_is_written_and_parsed() {
        for kind in Kind::ALL {
            assert_eq!(kind.as_str().parse::<Kind>(), Ok(kind));
        }
        assert!(matches!("PTR".parse::<Kind>(), Err(Error::Reject(_))));
    }

    #[test]
    fn a_plan_is_written_as_a_person_reads_it() {
        let machine = Machine {
            host: "forge".into(),
            platform: Platform::Aarch64Linux,
            settings: BTreeMap::from([("zone".into(), "us-central1-a".into())]),
            image: "aarch64-linux.raw.zst".into(),
            credential: b"credential".to_vec(),
            addresses: vec!["203.0.113.7".into()],
            ports: Ports {
                tcp: vec![22, 443],
                udp: vec![41641],
            },
        };
        let bucket = Bucket {
            name: "backups".into(),
            settings: BTreeMap::from([("location".into(), "EU".into())]),
        };
        let lines = [
            Change::Create(record("example.org", Kind::Mx, "10 mail.example.org")).to_string(),
            Change::Update {
                from: record("www.example.org", Kind::A, "192.0.2.1"),
                to: record("www.example.org", Kind::A, "192.0.2.2"),
            }
            .to_string(),
            Change::Delete(bucket).to_string(),
            Change::Create(machine).to_string(),
            Outcome::<Record>::Failed("api.example.org answered 403: no".into()).to_string(),
        ];
        expect![[r#"
            + example.org MX 10 mail.example.org
            ~ www.example.org A 192.0.2.1 -> www.example.org A 192.0.2.2
            - backups location=EU
            + forge aarch64-linux zone=us-central1-a tcp 22,443 udp 41641 at 203.0.113.7
            failed: api.example.org answered 403: no"#]]
        .assert_eq(&lines.join("\n"));
    }

    // A change crosses as the postcard of its WIT variant: the case's index, then its payload,
    // an update's `from` before its `to`.
    #[test]
    fn a_change_is_laid_out_as_its_wit_variant() {
        let from = record("a.example.org", Kind::A, "192.0.2.1");
        let to = record("a.example.org", Kind::A, "192.0.2.2");
        let update = Change::Update {
            from: from.clone(),
            to: to.clone(),
        };
        let mut expected = vec![1];
        expected.extend(crate::encode(&from));
        expected.extend(crate::encode(&to));
        assert_eq!(crate::encode(&update), expected);
        let settings = BTreeMap::from([("a".to_owned(), "b".to_owned())]);
        let pairs = vec![("a".to_owned(), "b".to_owned())];
        assert_eq!(crate::encode(&settings), crate::encode(&pairs));
    }
}
