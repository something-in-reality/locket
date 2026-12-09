//! The values of the providers' interfaces, generated from their WIT, and the request of each of
//! their functions.
//!
//! `locket:machine/provider` ([`machine`]), `locket:dns/provider` ([`dns`]),
//! `locket:bucket/provider` ([`bucket`]) and `locket:account/provider` ([`account`]) each plan:
//! read a vendor's account and return the changes that make it hold what is stated. Each then
//! applies: makes the changes a plan returned and answers an outcome for each.
//! `locket:machine/provider` also lists the machines it made, as the account holds them, with the
//! addresses the account assigned them. `locket:cost/provider` ([`cost`]) answers what an account
//! was charged.
//!
//! Each package's values are its interface `types`, which its `provider` uses: wit-bindgen
//! generates them here once, serde-derived, and a component that exports the interface takes
//! them through its bindings' `with`. A value's postcard is the value the kernel carries.
//!
//! Each writes itself as a person reads it in a plan: a change as `+`, `~`, `±` or `-` and its
//! resource.

use std::fmt;
use std::str::FromStr;

use crate::Error;
use crate::declaration;
use crate::native::Request;

/// wit-bindgen's types of the interfaces `types` of `locket:machine`, `locket:dns`,
/// `locket:bucket`, `locket:account`, `locket:cost` and `locket:deploy`.
#[allow(
    missing_docs,
    missing_debug_implementations,
    unsafe_code,
    clippy::all,
    clippy::pedantic,
    reason = "wit-bindgen generates the items and documents what the WIT documents"
)]
pub(crate) mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:schema;

            world values {
                import locket:machine/types@1.0.0;
                import locket:dns/types@1.0.0;
                import locket:bucket/types@1.0.0;
                import locket:account/types@1.0.0;
                import locket:cost/types@1.0.0;
                import locket:deploy/types@1.0.0;
            }
        "#,
        path: [
            "../locket/wit/component.wit",
            "../locket/wit/machine.wit",
            "../locket/wit/dns.wit",
            "../locket/wit/bucket.wit",
            "../locket/wit/account.wit",
            "../locket/wit/cost.wit",
            "../locket/wit/deploy.wit",
        ],
        additional_derives: [
            serde::Serialize,
            serde::Deserialize,
            postcard_schema::Schema,
            PartialEq,
            Eq,
            PartialOrd,
            Ord,
            Hash,
        ],
        generate_all,
        generate_unused_types: true,
    });
}

/// `locket:machine/provider`: the machines hosts run on.
pub mod machine {
    pub use super::bindings::locket::machine::types::{
        Change, Machine, Outcome, Platform, Ports, Update,
    };

    use super::Request;

    /// The interface, as a world names it.
    pub const INTERFACE: &str = "locket:machine/provider@1.0.0";

    /// `plan`: the changes that make the account hold `machines`.
    #[derive(
        Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
    )]
    pub struct Plan {
        /// The machines stated.
        pub machines: Vec<Machine>,
    }

    impl Request for Plan {
        const INTERFACE: &'static str = INTERFACE;
        const FUNCTION: &'static str = "plan";
        type Response = Vec<Change>;
    }

    /// `apply`: makes the changes a plan returned.
    #[derive(
        Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
    )]
    pub struct Apply {
        /// The changes, in order.
        pub changes: Vec<Change>,
    }

    impl Request for Apply {
        const INTERFACE: &'static str = INTERFACE;
        const FUNCTION: &'static str = "apply";
        type Response = Vec<Outcome>;
    }

    /// `machines`: each machine the provider made for this locket, as the account holds it.
    #[derive(
        Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
    )]
    pub struct Machines;

    impl Request for Machines {
        const INTERFACE: &'static str = INTERFACE;
        const FUNCTION: &'static str = "machines";
        type Response = Vec<Machine>;
    }
}

/// `locket:dns/provider`: the DNS records of the locket's names.
pub mod dns {
    pub use super::bindings::locket::dns::types::{Change, Kind, Outcome, Record, Update};

    use super::Request;

    /// The interface, as a world names it.
    pub const INTERFACE: &str = "locket:dns/provider@1.0.0";

    /// `plan`: the changes that make the account hold `records`.
    #[derive(
        Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
    )]
    pub struct Plan {
        /// The records stated.
        pub records: Vec<Record>,
    }

    impl Request for Plan {
        const INTERFACE: &'static str = INTERFACE;
        const FUNCTION: &'static str = "plan";
        type Response = Vec<Change>;
    }

    /// `apply`: makes the changes a plan returned.
    #[derive(
        Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
    )]
    pub struct Apply {
        /// The changes, in order.
        pub changes: Vec<Change>,
    }

    impl Request for Apply {
        const INTERFACE: &'static str = INTERFACE;
        const FUNCTION: &'static str = "apply";
        type Response = Vec<Outcome>;
    }
}

/// `locket:bucket/provider`: the buckets of object storage.
pub mod bucket {
    pub use super::bindings::locket::bucket::types::{Bucket, Change, Outcome, Update};

    use super::Request;

    /// The interface, as a world names it.
    pub const INTERFACE: &str = "locket:bucket/provider@1.0.0";

    /// `plan`: the changes that make the account hold `buckets`.
    #[derive(
        Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
    )]
    pub struct Plan {
        /// The buckets stated.
        pub buckets: Vec<Bucket>,
    }

    impl Request for Plan {
        const INTERFACE: &'static str = INTERFACE;
        const FUNCTION: &'static str = "plan";
        type Response = Vec<Change>;
    }

    /// `apply`: makes the changes a plan returned.
    #[derive(
        Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
    )]
    pub struct Apply {
        /// The changes, in order.
        pub changes: Vec<Change>,
    }

    impl Request for Apply {
        const INTERFACE: &'static str = INTERFACE;
        const FUNCTION: &'static str = "apply";
        type Response = Vec<Outcome>;
    }
}

/// `locket:account/provider`: a vendor's account, held to its file.
pub mod account {
    pub use super::bindings::locket::account::types::{Change, Outcome, Resource, Update};

    use super::Request;

    /// The interface, as a world names it.
    pub const INTERFACE: &str = "locket:account/provider@1.0.0";

    /// `plan`: the changes that make the account hold what its file states.
    #[derive(
        Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
    )]
    pub struct Plan {
        /// The account's name: its file's stem.
        pub account: String,
        /// The text of its file.
        pub settings: String,
    }

    impl Request for Plan {
        const INTERFACE: &'static str = INTERFACE;
        const FUNCTION: &'static str = "plan";
        type Response = Vec<Change>;
    }

    /// `apply`: makes the changes a plan of the account returned.
    #[derive(
        Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
    )]
    pub struct Apply {
        /// The account's name.
        pub account: String,
        /// The changes, in order.
        pub changes: Vec<Change>,
    }

    impl Request for Apply {
        const INTERFACE: &'static str = INTERFACE;
        const FUNCTION: &'static str = "apply";
        type Response = Vec<Outcome>;
    }
}

/// `locket:cost/provider`: what an account was charged.
pub mod cost {
    pub use super::bindings::locket::cost::types::{Charge, Month};

    use super::Request;

    /// The interface, as a world names it.
    pub const INTERFACE: &str = "locket:cost/provider@1.0.0";

    /// `cost`: what the account was charged in its current and its previous invoice month; none
    /// where its file names no billing export.
    #[derive(
        Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
    )]
    pub struct Cost {
        /// The account's name: its file's stem.
        pub account: String,
        /// The text of its file.
        pub settings: String,
    }

    impl Request for Cost {
        const INTERFACE: &'static str = INTERFACE;
        const FUNCTION: &'static str = "cost";
        type Response = Option<Vec<Month>>;
    }

    impl Month {
        /// Returns the amount of every charge of the month, in millionths of its currency's unit.
        pub fn total(&self) -> i64 {
            self.charges.iter().map(|charge| charge.micros).sum()
        }
    }
}

impl From<declaration::Platform> for machine::Platform {
    /// Returns the platform as the interfaces carry it.
    fn from(platform: declaration::Platform) -> machine::Platform {
        match platform {
            declaration::Platform::Aarch64Linux => machine::Platform::Aarch64Linux,
            declaration::Platform::X86_64Linux => machine::Platform::X8664Linux,
            declaration::Platform::Aarch64Darwin => machine::Platform::Aarch64Darwin,
        }
    }
}

impl From<machine::Platform> for declaration::Platform {
    /// Returns the platform as the declaration states it.
    fn from(platform: machine::Platform) -> declaration::Platform {
        match platform {
            machine::Platform::Aarch64Linux => declaration::Platform::Aarch64Linux,
            machine::Platform::X8664Linux => declaration::Platform::X86_64Linux,
            machine::Platform::Aarch64Darwin => declaration::Platform::Aarch64Darwin,
        }
    }
}

impl fmt::Display for machine::Platform {
    /// Writes the platform's name in nix: `aarch64-linux`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&declaration::Platform::from(*self), f)
    }
}

impl dns::Kind {
    /// Each type, in the order of its WIT `enum`.
    pub const ALL: [dns::Kind; 9] = [
        dns::Kind::A,
        dns::Kind::Aaaa,
        dns::Kind::Caa,
        dns::Kind::Cname,
        dns::Kind::Mx,
        dns::Kind::Ns,
        dns::Kind::Srv,
        dns::Kind::Tlsa,
        dns::Kind::Txt,
    ];

    /// Returns the type's name: `A`, `AAAA`, `MX`.
    pub const fn as_str(self) -> &'static str {
        match self {
            dns::Kind::A => "A",
            dns::Kind::Aaaa => "AAAA",
            dns::Kind::Caa => "CAA",
            dns::Kind::Cname => "CNAME",
            dns::Kind::Mx => "MX",
            dns::Kind::Ns => "NS",
            dns::Kind::Srv => "SRV",
            dns::Kind::Tlsa => "TLSA",
            dns::Kind::Txt => "TXT",
        }
    }
}

impl fmt::Display for dns::Kind {
    /// Writes the type's name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for dns::Kind {
    type Err = Error;

    /// Parses a type's name, as [`dns::Kind::as_str`] writes it.
    fn from_str(s: &str) -> Result<dns::Kind, Error> {
        dns::Kind::ALL
            .into_iter()
            .find(|kind| kind.as_str() == s)
            .ok_or_else(|| Error::Reject(format!("unknown record type `{s}`")))
    }
}

/// Writes each of `settings` as ` <name>=<value>`.
fn settings(f: &mut fmt::Formatter<'_>, settings: &[(String, String)]) -> fmt::Result {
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

impl fmt::Display for machine::Machine {
    /// Writes the host, its platform, its settings as their table, its ports and its addresses:
    /// `forge aarch64-linux { zone = "us-central1-a" } tcp 22,443 at 203.0.113.7`. Its credential
    /// is never written.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.host, self.platform, self.settings)?;
        ports(f, "tcp", &self.ports.tcp)?;
        ports(f, "udp", &self.ports.udp)?;
        if !self.addresses.is_empty() {
            write!(f, " at {}", self.addresses.join(", "))?;
        }
        Ok(())
    }
}

impl fmt::Display for dns::Record {
    /// Writes the record as a zone file's line without its TTL: `example.org MX 10 mail.example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.name, self.kind, self.value)
    }
}

impl fmt::Display for account::Resource {
    /// Writes what the thing is, its name and its state: `setting ssl "strict"`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.kind, self.name, self.value)
    }
}

impl fmt::Display for bucket::Bucket {
    /// Writes the bucket's name and its settings: `backups location=EU`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        settings(f, &self.settings)
    }
}

/// Implements `Display` for a package's `change`, with its case `$replace` where it has one, and
/// its `outcome`.
macro_rules! written {
    ($package:ident $(, $replace:ident)?) => {
        impl fmt::Display for $package::Change {
            /// Writes `+` and the resource made, `~` and the resource as held and as stated, `±`
            /// and the resource replaced as held and as stated, or `-` and the resource removed.
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    $package::Change::Create(resource) => write!(f, "+ {resource}"),
                    $package::Change::Update(update) => {
                        write!(f, "~ {} -> {}", update.from, update.to)
                    }
                    $($package::Change::$replace(update) => {
                        write!(f, "± {} -> {}", update.from, update.to)
                    })?
                    $package::Change::Delete(resource) => write!(f, "- {resource}"),
                }
            }
        }

        impl fmt::Display for $package::Outcome {
            /// Writes `made` and the resource, `deleted`, or `failed` and why.
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    $package::Outcome::Made(resource) => write!(f, "made {resource}"),
                    $package::Outcome::Deleted => f.write_str("deleted"),
                    $package::Outcome::Failed(reason) => write!(f, "failed: {reason}"),
                }
            }
        }
    };
}

written!(machine, Replace);
written!(dns);
written!(bucket);
written!(account);

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    fn record(name: &str, kind: dns::Kind, value: &str) -> dns::Record {
        dns::Record {
            name: name.into(),
            kind,
            value: value.into(),
        }
    }

    fn setting(value: &str) -> account::Resource {
        account::Resource {
            kind: "setting".into(),
            name: "ssl".into(),
            value: value.into(),
        }
    }

    #[test]
    fn a_kind_is_written_and_parsed() {
        for kind in dns::Kind::ALL {
            assert_eq!(kind.as_str().parse::<dns::Kind>(), Ok(kind));
        }
        assert!(matches!("PTR".parse::<dns::Kind>(), Err(Error::Reject(_))));
    }

    #[test]
    fn a_plan_is_written_as_a_person_reads_it() {
        let machine = machine::Machine {
            host: "forge".into(),
            platform: machine::Platform::Aarch64Linux,
            settings: r#"{ zone = "us-central1-a", disk = "50GiB" }"#.into(),
            image: "aarch64-linux.raw.zst".into(),
            credential: b"credential".to_vec(),
            addresses: vec!["203.0.113.7".into()],
            ports: machine::Ports {
                tcp: vec![22, 443],
                udp: vec![41641],
            },
        };
        let backups = bucket::Bucket {
            name: "backups".into(),
            settings: vec![("location".into(), "EU".into())],
        };
        let lines = [
            dns::Change::Create(record("example.org", dns::Kind::Mx, "10 mail.example.org"))
                .to_string(),
            dns::Change::Update(dns::Update {
                from: record("www.example.org", dns::Kind::A, "192.0.2.1"),
                to: record("www.example.org", dns::Kind::A, "192.0.2.2"),
            })
            .to_string(),
            bucket::Change::Delete(backups).to_string(),
            machine::Change::Create(machine.clone()).to_string(),
            machine::Change::Replace(machine::Update {
                from: machine.clone(),
                to: machine::Machine {
                    settings: r#"{ zone = "us-central1-b", disk = "50GiB" }"#.into(),
                    addresses: Vec::new(),
                    ..machine
                },
            })
            .to_string(),
            account::Change::Update(account::Update {
                from: setting("\"off\""),
                to: setting("\"strict\""),
            })
            .to_string(),
            dns::Outcome::Failed("api.example.org answered 403: no".into()).to_string(),
        ];
        expect![[r#"
            + example.org MX 10 mail.example.org
            ~ www.example.org A 192.0.2.1 -> www.example.org A 192.0.2.2
            - backups location=EU
            + forge aarch64-linux { zone = "us-central1-a", disk = "50GiB" } tcp 22,443 udp 41641 at 203.0.113.7
            ± forge aarch64-linux { zone = "us-central1-a", disk = "50GiB" } tcp 22,443 udp 41641 at 203.0.113.7 -> forge aarch64-linux { zone = "us-central1-b", disk = "50GiB" } tcp 22,443 udp 41641
            ~ setting ssl "off" -> setting ssl "strict"
            failed: api.example.org answered 403: no"#]]
        .assert_eq(&lines.join("\n"));
    }

    // A change crosses as the postcard of its WIT variant: the case's index, then its payload,
    // an update's `from` before its `to`.
    #[test]
    fn a_change_is_laid_out_as_its_wit_variant() {
        let from = record("a.example.org", dns::Kind::A, "192.0.2.1");
        let to = record("a.example.org", dns::Kind::A, "192.0.2.2");
        let update = dns::Change::Update(dns::Update {
            from: from.clone(),
            to: to.clone(),
        });
        let mut expected = vec![1];
        expected.extend(crate::encode(&from));
        expected.extend(crate::encode(&to));
        assert_eq!(crate::encode(&update), expected);
    }
}
