//! The values of the providers' interfaces, generated from their WIT, and the request of each of
//! their functions.
//!
//! Every provider's interface names the [`Account`] a request reaches, and plans and applies in
//! the shared [`Change`] and [`Outcome`] of `locket:provider/types`, each over a [`Resource`], a
//! thing an account holds as a plan shows it. A plan, [`Plan`], reads an account and returns the
//! changes that make it hold what is stated; an apply, [`Apply`], plans again and makes each
//! change consented to that the plan still holds. `locket:machine/provider` ([`machine`]),
//! `locket:dns/provider` ([`dns`]), `locket:bucket/provider` ([`bucket`]) and
//! `locket:account/provider` each plan and apply what they state; `locket:machine/provider` also
//! lists the machines it made ([`machine::Machines`]), `locket:bucket/provider` what a bucket's
//! writers need ([`bucket::Access`]), and `locket:cost/provider` ([`cost`]) answers what an
//! account was charged.
//!
//! Each package's values are its interface `types`, which its `provider` uses: wit-bindgen
//! generates them here once, serde-derived, and a component that exports the interface takes
//! them through its bindings' `with`. A value's postcard is the value the kernel carries.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::declaration;
use crate::interface::{ACCOUNT, BUCKET, DNS, MACHINE};
use crate::native::Request;
use crate::{Error, Schema};

/// wit-bindgen's types of the interfaces `types` of `locket:provider`, `locket:machine`,
/// `locket:dns`, `locket:bucket`, `locket:cost` and `locket:deploy`.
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
                import locket:provider/types@1.0.0;
                import locket:machine/types@1.0.0;
                import locket:dns/types@1.0.0;
                import locket:bucket/types@1.0.0;
                import locket:cost/types@1.0.0;
                import locket:deploy/types@1.0.0;
            }
        "#,
        path: [
            "../locket/wit/component.wit",
            "../locket/wit/provider.wit",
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

pub use bindings::locket::provider::types::{Account, Change, Outcome, Resource, Update};

/// `plan`: the changes that make `account` hold `stated`.
///
/// `stated` is the machines, the records or the buckets a provider's interface takes, or `()`
/// for `locket:account/provider`, whose account's file states what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Plan<S> {
    /// The account.
    pub account: Account,
    /// What is stated of it.
    pub stated: S,
}

/// `apply`: plans `stated` again and makes each change of `consented` the plan holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Apply<S> {
    /// The account.
    pub account: Account,
    /// What is stated of it, as its plan stated it.
    pub stated: S,
    /// The changes a person consented to, in order.
    pub consented: Vec<Change>,
}

impl Request for Plan<Vec<machine::Machine>> {
    const INTERFACE: &'static str = MACHINE;
    const FUNCTION: &'static str = "plan";
    type Response = Vec<Change>;
}

impl Request for Apply<Vec<machine::Machine>> {
    const INTERFACE: &'static str = MACHINE;
    const FUNCTION: &'static str = "apply";
    type Response = Vec<Outcome>;
}

impl Request for Plan<Vec<dns::Record>> {
    const INTERFACE: &'static str = DNS;
    const FUNCTION: &'static str = "plan";
    type Response = Vec<Change>;
}

impl Request for Apply<Vec<dns::Record>> {
    const INTERFACE: &'static str = DNS;
    const FUNCTION: &'static str = "apply";
    type Response = Vec<Outcome>;
}

impl Request for Plan<Vec<bucket::Bucket>> {
    const INTERFACE: &'static str = BUCKET;
    const FUNCTION: &'static str = "plan";
    type Response = Vec<Change>;
}

impl Request for Apply<Vec<bucket::Bucket>> {
    const INTERFACE: &'static str = BUCKET;
    const FUNCTION: &'static str = "apply";
    type Response = Vec<Outcome>;
}

impl Request for Plan<()> {
    const INTERFACE: &'static str = ACCOUNT;
    const FUNCTION: &'static str = "plan";
    type Response = Vec<Change>;
}

impl Request for Apply<()> {
    const INTERFACE: &'static str = ACCOUNT;
    const FUNCTION: &'static str = "apply";
    type Response = Vec<Outcome>;
}

/// `locket:machine/provider`: the machines hosts run on.
pub mod machine {
    pub use super::bindings::locket::machine::types::{Held, Machine, Platform, Ports};

    use serde::{Deserialize, Serialize};

    use super::{Account, Request, Schema};
    use crate::interface::MACHINE;

    /// The kind of a machine, as a plan names it.
    pub const KIND: &str = "machine";

    /// `machines`: each machine the provider made for this locket in `account`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
    pub struct Machines {
        /// The account.
        pub account: Account,
    }

    impl Request for Machines {
        const INTERFACE: &'static str = MACHINE;
        const FUNCTION: &'static str = "machines";
        type Response = Vec<Held>;
    }
}

/// `locket:dns/provider`: the DNS records of the locket's names.
pub mod dns {
    pub use super::bindings::locket::dns::types::{Kind, Record};

    /// The kind of a record, as a plan names it.
    pub const KIND: &str = "record";
}

/// `locket:bucket/provider`: the buckets of object storage hosts' services write.
pub mod bucket {
    pub use super::bindings::locket::bucket::types::{Bucket, BucketAccess};

    use serde::{Deserialize, Serialize};

    use super::{Account, Request, Schema};
    use crate::interface::BUCKET;

    /// The kind of a bucket, as a plan names it.
    pub const KIND: &str = "bucket";

    /// `access`: what the hosts' services need to write each of `buckets`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
    pub struct Access {
        /// The account.
        pub account: Account,
        /// The buckets.
        pub buckets: Vec<Bucket>,
    }

    impl Request for Access {
        const INTERFACE: &'static str = BUCKET;
        const FUNCTION: &'static str = "access";
        type Response = Vec<BucketAccess>;
    }
}

/// `locket:cost/provider`: what an account was charged.
pub mod cost {
    pub use super::bindings::locket::cost::types::{Charge, Month};

    use serde::{Deserialize, Serialize};

    use super::{Account, Request, Schema};
    use crate::interface::COST;

    /// `cost`: what `account` was charged in its current and its previous invoice month; none
    /// where its file names no billing export.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
    pub struct Cost {
        /// The account.
        pub account: Account,
    }

    impl Request for Cost {
        const INTERFACE: &'static str = COST;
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

impl fmt::Display for dns::Record {
    /// Writes the record as a zone file's line without its TTL: `example.org MX 10 mail.example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.name, self.kind, self.value)
    }
}

impl fmt::Display for Resource {
    /// Writes what the thing is, its name and its state: `setting ssl "strict"`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.kind, self.name)?;
        if !self.state.is_empty() {
            write!(f, " {}", self.state)?;
        }
        Ok(())
    }
}

impl fmt::Display for Change {
    /// Writes `+` and the thing made, `~` and the thing as held and as stated, `±` and the thing
    /// replaced as held and as stated, or `-` and the thing removed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Change::Create(resource) => write!(f, "+ {resource}"),
            Change::Update(update) => write!(f, "~ {} -> {}", update.from, update.to),
            Change::Replace(update) => write!(f, "± {} -> {}", update.from, update.to),
            Change::Delete(resource) => write!(f, "- {resource}"),
        }
    }
}

impl fmt::Display for Outcome {
    /// Writes `made` and the thing, `deleted`, `left` and why, or `failed` and why.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Made(resource) => write!(f, "made {resource}"),
            Outcome::Deleted => f.write_str("deleted"),
            Outcome::Left(reason) => write!(f, "left: {reason}"),
            Outcome::Failed(reason) => write!(f, "failed: {reason}"),
        }
    }
}

impl Change {
    /// Returns the thing the change makes, or deletes: the stated one, or the held one of a
    /// deletion.
    pub fn resource(&self) -> &Resource {
        match self {
            Change::Create(resource) | Change::Delete(resource) => resource,
            Change::Update(update) | Change::Replace(update) => &update.to,
        }
    }
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    fn resource(kind: &str, name: &str, state: &str) -> Resource {
        Resource {
            kind: kind.into(),
            name: name.into(),
            state: state.into(),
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
        let record = |state: &str| resource("record", "www.example.org A", state);
        let forge = |zone: &str| {
            resource(
                "machine",
                "forge",
                &format!(r#"aarch64-linux {{ zone = "{zone}" }} tcp 22,443"#),
            )
        };
        let setting = |state: &str| resource("setting", "ssl", state);
        let lines = [
            Change::Create(resource("record", "example.org MX", "10 mail.example.org")).to_string(),
            Change::Update(Update {
                from: record("192.0.2.1"),
                to: record("192.0.2.2"),
            })
            .to_string(),
            Change::Replace(Update {
                from: forge("us-central1-a"),
                to: forge("us-central1-b"),
            })
            .to_string(),
            Change::Delete(resource("bucket", "vm backup", "")).to_string(),
            Change::Update(Update {
                from: setting("\"off\""),
                to: setting("\"strict\""),
            })
            .to_string(),
            Outcome::Left("the plan no longer holds it".into()).to_string(),
            Outcome::Failed("api.example.org answered 403: no".into()).to_string(),
        ];
        expect![[r#"
            + record example.org MX 10 mail.example.org
            ~ record www.example.org A 192.0.2.1 -> record www.example.org A 192.0.2.2
            ± machine forge aarch64-linux { zone = "us-central1-a" } tcp 22,443 -> machine forge aarch64-linux { zone = "us-central1-b" } tcp 22,443
            - bucket vm backup
            ~ setting ssl "off" -> setting ssl "strict"
            left: the plan no longer holds it
            failed: api.example.org answered 403: no"#]]
        .assert_eq(&lines.join("\n"));
    }

    // A change crosses as the postcard of its WIT variant: the case's index, then its payload,
    // an update's `from` before its `to`.
    #[test]
    fn a_change_is_laid_out_as_its_wit_variant() {
        let from = resource("record", "a.example.org A", "192.0.2.1");
        let to = resource("record", "a.example.org A", "192.0.2.2");
        let update = Change::Update(Update {
            from: from.clone(),
            to: to.clone(),
        });
        let mut expected = vec![1];
        expected.extend(crate::encode(&from));
        expected.extend(crate::encode(&to));
        assert_eq!(crate::encode(&update), expected);
    }
}
