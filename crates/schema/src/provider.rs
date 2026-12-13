//! The values of the provider interfaces, generated from their WIT, and the request type of each
//! of their functions.
//!
//! Every provider interface takes the [`Account`] that a request targets, and its plans and
//! applies use the shared [`Change`] and [`Outcome`] of `locket:provider/types`, each describing a
//! [`Resource`]: an object in an account, as a plan shows it. A plan reads an account and returns
//! the changes that would bring it in line with the declaration; an apply plans again and applies
//! the one consented change if the new plan still contains it. The apply of
//! `locket:machine/provider` carries, as the request's single stream, the image from which a
//! change that creates a machine creates its disk, and an empty stream for any other change.
//! `locket:machine/provider` ([`machine`]), `locket:dns/provider` ([`dns`]),
//! `locket:bucket/provider` ([`bucket`]) and `locket:account/provider` ([`account`]) each plan
//! and apply their declared resources, described by [`Stated`]. `locket:machine/provider` also
//! lists the machines it created ([`machine::Machines`]), `locket:bucket/provider` returns what a
//! bucket's writers need ([`bucket::Access`]), and `locket:cost/provider` ([`cost`]) returns what
//! an account was charged.
//!
//! The values of each package are defined in its interface `types`, which its `provider` uses.
//! wit-bindgen generates them once here, with serde derives, and a component that exports the
//! interface reuses them through the `with` option of its bindings. The kernel carries each value
//! as its postcard encoding. The crate's build script generates the request type of each
//! function from the WIT.

use std::fmt;
use std::str::FromStr;

use crate::native::Request;
use crate::{ParseError, declaration};

/// The wit-bindgen types of the `types` interfaces of `locket:provider`, `locket:machine`,
/// `locket:dns`, `locket:bucket` and `locket:cost`.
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

/// The resources that a provider interface declares for an account, and the requests that plan
/// and apply them: the machines, the records or the buckets, or `()` for
/// `locket:account/provider`, whose account file specifies the contents of the account.
pub trait Stated: Clone {
    /// The interface's `plan`: the changes that would bring the account in line with the
    /// declared resources.
    type Plan: Request<Response = Vec<Change>> + Clone;
    /// The interface's `apply`: plans again and applies the consented change if the new plan
    /// contains it.
    type Apply: Request<Response = Outcome> + Clone;

    /// Returns the plan of `self` in `account`.
    fn plan(self, account: Account) -> Self::Plan;

    /// Returns the apply of `self` in `account`, which applies `consented`.
    fn apply(self, account: Account, consented: Change) -> Self::Apply;
}

impl Stated for Vec<machine::Machine> {
    type Plan = machine::Plan;
    type Apply = machine::Apply;

    fn plan(self, account: Account) -> machine::Plan {
        machine::Plan {
            account,
            machines: self,
        }
    }

    fn apply(self, account: Account, consented: Change) -> machine::Apply {
        machine::Apply {
            account,
            machines: self,
            consented,
        }
    }
}

impl Stated for Vec<dns::Record> {
    type Plan = dns::Plan;
    type Apply = dns::Apply;

    fn plan(self, account: Account) -> dns::Plan {
        dns::Plan {
            account,
            records: self,
        }
    }

    fn apply(self, account: Account, consented: Change) -> dns::Apply {
        dns::Apply {
            account,
            records: self,
            consented,
        }
    }
}

impl Stated for Vec<bucket::Bucket> {
    type Plan = bucket::Plan;
    type Apply = bucket::Apply;

    fn plan(self, account: Account) -> bucket::Plan {
        bucket::Plan {
            account,
            buckets: self,
        }
    }

    fn apply(self, account: Account, consented: Change) -> bucket::Apply {
        bucket::Apply {
            account,
            buckets: self,
            consented,
        }
    }
}

impl Stated for () {
    type Plan = account::Plan;
    type Apply = account::Apply;

    fn plan(self, account: Account) -> account::Plan {
        account::Plan { account }
    }

    fn apply(self, account: Account, consented: Change) -> account::Apply {
        account::Apply { account, consented }
    }
}

/// `locket:machine/provider`: the machines that hosts run on.
pub mod machine {
    pub use super::bindings::locket::machine::types::{Held, Machine, Platform, Ports};

    /// The kind of a machine in a plan.
    pub const KIND: &str = "machine";

    /// A guest of a host of the locket, as specified in its machine's settings. This is locket's
    /// format for a machine created on a host, `{ host, memory, disk }`, without the host, which
    /// is the machine's account. The settings contain this value as a TOML inline table.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct Guest {
        /// The memory, in bytes.
        pub memory: u64,
        /// The size of the disk, in bytes.
        pub disk: u64,
    }

    impl std::fmt::Display for Guest {
        /// Writes its memory and disk, each in the largest binary unit that divides it:
        /// `12GiB memory, 100GiB disk`.
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{} memory, {} disk", Size(self.memory), Size(self.disk))
        }
    }

    /// A size in bytes, written as a whole number and the largest binary unit that divides it,
    /// `16GiB`, as a hypervisor's file writes one.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Size(pub u64);

    impl std::fmt::Display for Size {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            const UNITS: [(&str, u64); 5] = [
                ("TiB", 1 << 40),
                ("GiB", 1 << 30),
                ("MiB", 1 << 20),
                ("KiB", 1 << 10),
                ("B", 1),
            ];
            let (name, unit) = (UNITS.iter())
                .find(|(_, unit)| self.0 != 0 && self.0.is_multiple_of(*unit))
                .unwrap_or(&("B", 1));
            write!(f, "{}{name}", self.0 / unit)
        }
    }

    include!(concat!(env!("OUT_DIR"), "/machine.rs"));
}

/// `locket:dns/provider`: the DNS records of the locket's hostnames.
pub mod dns {
    pub use super::bindings::locket::dns::types::{Kind, Record};

    /// The kind of a record in a plan.
    pub const KIND: &str = "record";

    include!(concat!(env!("OUT_DIR"), "/dns.rs"));
}

/// `locket:bucket/provider`: the object storage buckets that the services of hosts write to.
pub mod bucket {
    pub use super::bindings::locket::bucket::types::{Bucket, BucketAccess};

    /// The kind of a bucket in a plan.
    pub const KIND: &str = "bucket";

    include!(concat!(env!("OUT_DIR"), "/bucket.rs"));
}

/// `locket:account/provider`: an account, kept in line with its file.
pub mod account {
    include!(concat!(env!("OUT_DIR"), "/account.rs"));
}

/// `locket:cost/provider`: the charges of an account.
pub mod cost {
    pub use super::bindings::locket::cost::types::{Charge, Month};

    include!(concat!(env!("OUT_DIR"), "/cost.rs"));

    impl Month {
        /// Returns the sum of all charges of the month, in millionths of the currency's unit.
        pub fn total(&self) -> i64 {
            self.charges.iter().map(|charge| charge.micros).sum()
        }
    }
}

impl From<declaration::Platform> for machine::Platform {
    /// Returns the platform as represented in the interfaces.
    fn from(platform: declaration::Platform) -> machine::Platform {
        match platform {
            declaration::Platform::Aarch64Linux => machine::Platform::Aarch64Linux,
            declaration::Platform::X86_64Linux => machine::Platform::X8664Linux,
            declaration::Platform::Aarch64Darwin => machine::Platform::Aarch64Darwin,
        }
    }
}

impl From<machine::Platform> for declaration::Platform {
    /// Returns the platform as represented in the declaration.
    fn from(platform: machine::Platform) -> declaration::Platform {
        match platform {
            machine::Platform::Aarch64Linux => declaration::Platform::Aarch64Linux,
            machine::Platform::X8664Linux => declaration::Platform::X86_64Linux,
            machine::Platform::Aarch64Darwin => declaration::Platform::Aarch64Darwin,
        }
    }
}

impl fmt::Display for machine::Platform {
    /// Writes the nix name of the platform, such as `aarch64-linux`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&declaration::Platform::from(*self), f)
    }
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
        if !self.state.is_empty() {
            write!(f, " {}", self.state)?;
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

/// Returns the changes that turn an account whose resources owned by the locket are `held` into
/// one whose resources are `stated`.
///
/// A resource is identified by its kind and name. An existing resource with the name of a
/// declared one is updated to it, unless their states are equal, and an existing resource whose
/// name is not declared is deleted. Each declared resource is first paired with an existing
/// resource of the same name and state, so among several resources with the same name, only
/// those that differ change. The changes follow the order of `stated`, then of `held`.
///
/// # Examples
///
/// ```
/// use schema::provider::{Change, Resource};
///
/// let thing = |name: &str, state: &str| Resource {
///     kind: "setting".into(),
///     name: name.into(),
///     state: state.into(),
/// };
/// let changes = schema::provider::diff(vec![thing("ssl", "strict")], vec![thing("ipv6", "on")]);
/// assert_eq!(
///     changes,
///     [Change::Create(thing("ssl", "strict")), Change::Delete(thing("ipv6", "on"))]
/// );
/// ```
pub fn diff(stated: Vec<Resource>, held: Vec<Resource>) -> Vec<Change> {
    let mut held: Vec<Option<Resource>> = held.into_iter().map(Some).collect();
    let mut unpaired = Vec::new();
    for stated in stated {
        let agreeing = held
            .iter_mut()
            .find(|held| held.as_ref().is_some_and(|held| *held == stated));
        match agreeing {
            Some(held) => *held = None,
            None => unpaired.push(stated),
        }
    }
    let mut changes = Vec::new();
    for to in unpaired {
        let from = held
            .iter_mut()
            .find(|held| held.as_ref().is_some_and(|held| named(held, &to)))
            .and_then(Option::take);
        changes.push(match from {
            Some(from) => Change::Update(Update { from, to }),
            None => Change::Create(to),
        });
    }
    changes.extend(held.into_iter().flatten().map(Change::Delete));
    changes
}

/// Returns whether `a` and `b` are the same resource, with the same kind and name.
fn named(a: &Resource, b: &Resource) -> bool {
    a.kind == b.kind && a.name == b.name
}

#[cfg(test)]
mod tests {
    use super::{Change, Resource, Update, diff};

    #[test]
    fn diff_creates_updates_and_deletes_by_kind_and_name() {
        let thing = |kind: &str, name: &str, state: &str| Resource {
            kind: kind.into(),
            name: name.into(),
            state: state.into(),
        };
        let stated = vec![
            thing("setting", "ipv6", "on"),
            thing("setting", "ssl", "strict"),
        ];
        let held = vec![
            thing("setting", "ssl", "full"),
            thing("record", "ipv6", "on"),
        ];
        let changes = [
            Change::Create(thing("setting", "ipv6", "on")),
            Change::Update(Update {
                from: thing("setting", "ssl", "full"),
                to: thing("setting", "ssl", "strict"),
            }),
            Change::Delete(thing("record", "ipv6", "on")),
        ];
        assert_eq!(diff(stated, held), changes);
    }

    #[test]
    fn diff_changes_only_the_differing_of_one_name() {
        let record = |address: &str| Resource {
            kind: "record".into(),
            name: "example.org A".into(),
            state: address.into(),
        };
        let stated = ["192.0.2.1", "192.0.2.2", "192.0.2.3"].map(record).to_vec();
        let held = ["192.0.2.9", "192.0.2.2", "192.0.2.1"].map(record).to_vec();
        let update = Update {
            from: record("192.0.2.9"),
            to: record("192.0.2.3"),
        };
        assert_eq!(diff(stated, held), [Change::Update(update)]);
    }
}
