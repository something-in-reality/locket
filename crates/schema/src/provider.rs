//! The values of `locket:infrastructure`, generated from its WIT, and the request type of each
//! function of its interfaces.
//!
//! Every interface takes the [`Account`] that a request targets, and its plans and applies use
//! the shared [`Change`] and [`Outcome`], each describing a
//! [`Resource`]: an object in an account, as a plan shows it. A plan reads an account and returns
//! the changes that would bring it in line with the declaration; an apply plans again and applies
//! the one consented change if the new plan still contains it. The apply of a change that creates
//! a machine carries its [`machine::Provision`]: the host's credential, and as the request's one
//! stream the image the provider creates the disk from. The apply of any other change carries
//! neither, and no plan carries a credential.
//! `locket:infrastructure/machine` ([`machine`]), `locket:infrastructure/dns` ([`dns`]),
//! `locket:infrastructure/bucket` ([`bucket`]) and `locket:infrastructure/account` ([`account`]) each plan
//! and apply their declared resources, described by [`Resources`]. `locket:infrastructure/machine` also
//! lists the machines it created ([`machine::Machines`]), and `locket:infrastructure/bucket` returns
//! what a bucket's writers need ([`bucket::Access`]).
//!
//! The values of every interface are defined in the package's interface `types` ([`types`]).
//! wit-bindgen generates them once here, with serde derives, and a component that exports an
//! interface reuses them through the `with` option of its bindings. The kernel carries each value
//! as its postcard encoding. The crate's build script generates the request type of each
//! function from the WIT.

use std::fmt;
use std::str::FromStr;

use crate::{ParseError, Request};

/// The wit-bindgen types of `locket:infrastructure/types` and `locket:kernel/host`.
pub(crate) mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:schema;

            world values {
                import locket:infrastructure/types@3.0.0;
                import locket:kernel/host@3.0.0;
            }
        "#,
        path: ["../locket/wit"],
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

pub use bindings::locket::infrastructure::types::{
    self, Account, Change, Outcome, Resource, Update,
};

/// The resources that a provider interface declares for an account, and the requests that plan
/// and apply them: the machines, the records or the buckets, or `()` for
/// `locket:infrastructure/account`, whose settings configure the contents of the account.
pub trait Resources: Clone {
    /// The interface's `plan`: the changes that would bring the account in line with the
    /// declared resources.
    type Plan: Request<Response = Vec<Change>> + Clone;
    /// The interface's `apply`: plans again and applies the consented change if the new plan
    /// contains it.
    type Apply: Request<Response = Outcome> + Clone;
    /// What the interface's `apply` creates a resource from besides its configuration: a
    /// machine's [`machine::Provision`], or `()`. The default is the value for a change that
    /// creates nothing.
    type Provision: Default;

    /// Returns the plan of `self` in `account`.
    fn plan(self, account: Account) -> Self::Plan;

    /// Returns the apply of `self` in `account`, which applies `consented` with `provision`.
    fn apply(self, account: Account, consented: Change, provision: Self::Provision) -> Self::Apply;
}

impl Resources for Vec<machine::Machine> {
    type Plan = machine::Plan;
    type Apply = machine::Apply;
    type Provision = Option<machine::Provision>;

    fn plan(self, account: Account) -> machine::Plan {
        machine::Plan {
            account,
            machines: self,
        }
    }

    fn apply(
        self,
        account: Account,
        consented: Change,
        provision: Option<machine::Provision>,
    ) -> machine::Apply {
        machine::Apply {
            account,
            machines: self,
            consented,
            provision,
        }
    }
}

impl Resources for Vec<dns::Record> {
    type Plan = dns::Plan;
    type Apply = dns::Apply;
    type Provision = ();

    fn plan(self, account: Account) -> dns::Plan {
        dns::Plan {
            account,
            records: self,
        }
    }

    fn apply(self, account: Account, consented: Change, (): ()) -> dns::Apply {
        dns::Apply {
            account,
            records: self,
            consented,
        }
    }
}

impl Resources for Vec<bucket::Bucket> {
    type Plan = bucket::Plan;
    type Apply = bucket::Apply;
    type Provision = ();

    fn plan(self, account: Account) -> bucket::Plan {
        bucket::Plan {
            account,
            buckets: self,
        }
    }

    fn apply(self, account: Account, consented: Change, (): ()) -> bucket::Apply {
        bucket::Apply {
            account,
            buckets: self,
            consented,
        }
    }
}

impl Resources for () {
    type Plan = account::Plan;
    type Apply = account::Apply;
    type Provision = ();

    fn plan(self, account: Account) -> account::Plan {
        account::Plan { account }
    }

    fn apply(self, account: Account, consented: Change, (): ()) -> account::Apply {
        account::Apply { account, consented }
    }
}

/// `locket:infrastructure/machine`: the machines that hosts run on.
pub mod machine {
    pub use super::types::{Held, Machine, Platform, Ports};

    /// The kind of a machine in a plan.
    pub const KIND: &str = "machine";

    /// The WIT record `provision` of [`Apply`]: what a `create` or `replace` creates a machine's
    /// disk from.
    ///
    /// The record's `image` is the request's one stream, carried alongside the value. The value
    /// encodes a stream as `()`, which postcard writes as no bytes, so this type's encoding is the
    /// record's.
    #[derive(
        Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, postcard_schema::Schema,
    )]
    pub struct Provision {
        /// The host's credential, which the provider writes on the disk's ESP.
        pub credential: Vec<u8>,
    }

    include!(concat!(env!("OUT_DIR"), "/infrastructure/machine.rs"));
}

/// `locket:infrastructure/dns`: the DNS records of the locket's hostnames.
pub mod dns {
    pub use super::types::{Kind, Record};

    /// The kind of a record in a plan.
    pub const KIND: &str = "record";

    include!(concat!(env!("OUT_DIR"), "/infrastructure/dns.rs"));
}

/// `locket:infrastructure/bucket`: the object storage buckets that the services of hosts write to.
pub mod bucket {
    pub use super::types::{Bucket, BucketAccess};

    /// The kind of a bucket in a plan.
    pub const KIND: &str = "bucket";

    include!(concat!(env!("OUT_DIR"), "/infrastructure/bucket.rs"));
}

/// `locket:infrastructure/account`: an account, kept in the state its settings configure.
pub mod account {
    include!(concat!(env!("OUT_DIR"), "/infrastructure/account.rs"));
}

impl dns::Kind {
    /// Every record type, in the order of the WIT `enum`.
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

    /// Returns the name of the record type, such as `A`, `AAAA` or `MX`.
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
    /// Writes the name of the record type.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for dns::Kind {
    type Err = ParseError;

    /// Parses the name of a record type, as returned by [`dns::Kind::as_str`].
    fn from_str(s: &str) -> Result<dns::Kind, ParseError> {
        dns::Kind::ALL
            .into_iter()
            .find(|kind| kind.as_str() == s)
            .ok_or_else(|| ParseError::new("record type", s))
    }
}

impl fmt::Display for dns::Record {
    /// Writes the record as a zone file line without the TTL: `example.org MX 10 mail.example.org`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.name, self.kind, self.value)
    }
}

impl fmt::Display for Resource {
    /// Writes the kind, name and state of the resource, such as `setting ssl "strict"`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.kind, self.name)?;
        if let Some(state) = &self.state {
            write!(f, " {state}")?;
        }
        Ok(())
    }
}

impl fmt::Display for Change {
    /// Writes `+` and the created resource, `~` and the resource as it exists and as declared,
    /// `±` and the replaced resource as it exists and as declared, or `-` and the removed
    /// resource.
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
    /// Writes `made` and the resource, `deleted`, `left` and the reason, or `failed` and the
    /// reason.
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
    /// Returns the resource that the change creates, updates or deletes: the declared resource,
    /// or the existing resource for a deletion.
    pub fn resource(&self) -> &Resource {
        match self {
            Change::Create(resource) | Change::Delete(resource) => resource,
            Change::Update(update) | Change::Replace(update) => &update.to,
        }
    }
}
