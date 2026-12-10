//! The values of the providers' interfaces, generated from their WIT, and the request of each of
//! their functions.
//!
//! Every provider's interface names the [`Account`] a request reaches, and plans and applies in
//! the shared [`Change`] and [`Outcome`] of `locket:provider/types`, each over a [`Resource`], a
//! thing an account holds as a plan shows it. A plan reads an account and returns the changes
//! that make it hold what is stated; an apply plans again and makes each change consented to
//! that the plan still holds. `locket:machine/provider` ([`machine`]), `locket:dns/provider`
//! ([`dns`]), `locket:bucket/provider` ([`bucket`]) and `locket:account/provider` ([`account`])
//! each plan and apply what they state, its [`Stated`]; `locket:machine/provider` also
//! lists the machines it made ([`machine::Machines`]), `locket:bucket/provider` what a bucket's
//! writers need ([`bucket::Access`]), and `locket:cost/provider` ([`cost`]) answers what an
//! account was charged.
//!
//! Each package's values are its interface `types`, which its `provider` uses: wit-bindgen
//! generates them here once, serde-derived, and a component that exports the interface takes
//! them through its bindings' `with`. A value's postcard is the value the kernel carries. The
//! request of each function is generated from the WIT by the crate's build.

use std::fmt;
use std::str::FromStr;

use crate::native::Request;
use crate::{Error, declaration};

/// wit-bindgen's types of the interfaces `types` of `locket:provider`, `locket:machine`,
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

/// What an interface of a provider states of an account, and its requests that plan and apply
/// it: the machines, the records or the buckets, or `()` for `locket:account/provider`, whose
/// account's file states what it holds.
pub trait Stated: Clone {
    /// The interface's `plan`: the changes that make the account hold what is stated.
    type Plan: Request<Response = Vec<Change>> + Clone;
    /// The interface's `apply`: plans again and makes each change consented to that the plan
    /// holds.
    type Apply: Request<Response = Vec<Outcome>> + Clone;

    /// Returns the plan of `self` in `account`.
    fn plan(self, account: Account) -> Self::Plan;

    /// Returns the apply of `self` in `account`, making the changes of `consented`.
    fn apply(self, account: Account, consented: Vec<Change>) -> Self::Apply;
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

    fn apply(self, account: Account, consented: Vec<Change>) -> machine::Apply {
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

    fn apply(self, account: Account, consented: Vec<Change>) -> dns::Apply {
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

    fn apply(self, account: Account, consented: Vec<Change>) -> bucket::Apply {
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

    fn apply(self, account: Account, consented: Vec<Change>) -> account::Apply {
        account::Apply { account, consented }
    }
}

/// `locket:machine/provider`: the machines hosts run on.
pub mod machine {
    pub use super::bindings::locket::machine::types::{Held, Machine, Platform, Ports};

    /// The kind of a machine, as a plan names it.
    pub const KIND: &str = "machine";

    include!(concat!(env!("OUT_DIR"), "/machine.rs"));
}

/// `locket:dns/provider`: the DNS records of the locket's names.
pub mod dns {
    pub use super::bindings::locket::dns::types::{Kind, Record};

    /// The kind of a record, as a plan names it.
    pub const KIND: &str = "record";

    include!(concat!(env!("OUT_DIR"), "/dns.rs"));
}

/// `locket:bucket/provider`: the buckets of object storage hosts' services write.
pub mod bucket {
    pub use super::bindings::locket::bucket::types::{Bucket, BucketAccess};

    /// The kind of a bucket, as a plan names it.
    pub const KIND: &str = "bucket";

    include!(concat!(env!("OUT_DIR"), "/bucket.rs"));
}

/// `locket:account/provider`: an account, kept as its file states it.
pub mod account {
    include!(concat!(env!("OUT_DIR"), "/account.rs"));
}

/// `locket:cost/provider`: what an account was charged.
pub mod cost {
    pub use super::bindings::locket::cost::types::{Charge, Month};

    include!(concat!(env!("OUT_DIR"), "/cost.rs"));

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

/// Returns the changes that make an account holding `held` of what the locket owns hold
/// `stated`.
///
/// A thing is its kind and its name: a held thing of a stated one's name is updated to it, unless
/// their states are equal, and a held thing of no stated name is deleted. Each stated thing is
/// paired first with a held thing of its name and state, so of several things of one name only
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

/// Returns whether `a` and `b` are one thing: of one kind and one name.
fn named(a: &Resource, b: &Resource) -> bool {
    a.kind == b.kind && a.name == b.name
}

#[cfg(test)]
mod tests {
    /// Returns the setting `name` whose state is `state`.
    fn setting(name: &str, state: u32) -> Resource {
        Resource {
            kind: "setting".into(),
            name: name.into(),
            state: state.to_string(),
        }
    }

    // A thing stated and not held is created, held and not stated deleted, and held of its name
    // with another state updated; a thing held as stated is left.
    #[test]
    fn a_diff_creates_updates_and_deletes() {
        let changes = diff(
            vec![setting("a", 1), setting("b", 2), setting("c", 3)],
            vec![setting("a", 1), setting("b", 1), setting("d", 4)],
        );
        assert_eq!(
            changes,
            [
                Change::Update(Update {
                    from: setting("b", 1),
                    to: setting("b", 2)
                }),
                Change::Create(setting("c", 3)),
                Change::Delete(setting("d", 4)),
            ]
        );
        assert_eq!(diff(vec![setting("a", 1)], vec![setting("a", 1)]), []);
    }

    // Of several things of one name, a stated thing pairs first with the held thing that agrees,
    // so only the one that differs is updated.
    #[test]
    fn a_diff_pairs_agreeing_things_first() {
        let changes = diff(
            vec![setting("a", 2), setting("a", 1)],
            vec![setting("a", 1), setting("a", 3)],
        );
        assert_eq!(
            changes,
            [Change::Update(Update {
                from: setting("a", 3),
                to: setting("a", 2)
            })]
        );
        let changes = diff(
            vec![setting("a", 1), setting("a", 2)],
            vec![setting("a", 1)],
        );
        assert_eq!(changes, [Change::Create(setting("a", 2))]);
    }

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
