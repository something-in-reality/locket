//! The values of `locket:infrastructure`, generated from its WIT, and the request type of each
//! function of its interfaces.
//!
//! Every interface takes the [`Account`] that a request targets, and its plans and applies use
//! the shared [`Change`] and [`Outcome`], each describing a
//! [`Resource`]: an object in an account, as a plan shows it. A plan reads an account and returns
//! the changes that would bring it in line with the declaration; an apply plans again and applies
//! the one consented change if the new plan still contains it. A change that creates a machine is
//! applied by `locket:infrastructure/machine`'s `create` ([`machine::Create`]), which carries its
//! [`machine::Provision`]: the host's credential, and as the request's one stream the image the
//! provider creates the disk from. No other request carries either.
//! `locket:infrastructure/machine` ([`machine`]) and `locket:infrastructure/bucket` ([`bucket`]) each
//! plan and apply their declared resources, described by [`Resources`]. `locket:infrastructure/machine` also
//! lists the machines it created ([`machine::Machines`]), and `locket:infrastructure/bucket` returns
//! what a bucket's writers need ([`bucket::Access`]).
//!
//! The values of every interface are defined in the package's interface `types` ([`types`]).
//! wit-bindgen generates them once here, with serde derives, and a component that exports an
//! interface reuses them through the `with` option of its bindings. The kernel carries each value
//! as its postcard encoding. The crate's build script generates the request type of each
//! function from the WIT.

use std::fmt;

use crate::Request;

/// The wit-bindgen types of `locket:infrastructure/types` and `locket:kernel/host`.
pub(crate) mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:schema;

            world values {
                import locket:infrastructure/types@4.0.0;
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
/// and apply them: the machines or the buckets.
pub trait Resources: Clone {
    /// The interface's `plan`: the changes that would bring the account in line with the
    /// declared resources.
    type Plan: Request<Response = Vec<Change>> + Clone;
    /// The interface's `apply`: plans again and applies the consented change if the new plan
    /// contains it. For machines, a change that creates one is applied by
    /// [`machine::Create`] instead.
    type Apply: Request<Response = Outcome> + Clone;

    /// Returns the plan of `self` in `account`.
    fn plan(self, account: Account) -> Self::Plan;

    /// Returns the apply of `self` in `account`, which applies `consented`.
    fn apply(self, account: Account, consented: Change) -> Self::Apply;
}

impl Resources for Vec<machine::Machine> {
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

impl Resources for Vec<bucket::Bucket> {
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

/// `locket:infrastructure/machine`: the machines that hosts run on.
pub mod machine {
    pub use super::types::{Existing, Machine, Platform, Ports};

    /// The kind of a machine in a plan.
    pub const KIND: &str = "machine";

    use std::fmt;

    use postcard_schema::Schema;
    use postcard_schema::schema::{DataModelType, NamedType, NamedValue};
    use zeroize::Zeroizing;

    /// The WIT record `provision` of [`Create`]: what a `create` or `replace` creates a machine's
    /// disk from.
    ///
    /// The record's `image` is the request's one stream, carried alongside the value. The value
    /// encodes a stream as `()`, which postcard writes as no bytes, so this type's encoding is the
    /// record's.
    #[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    pub struct Provision {
        /// The host's credential, which the provider writes on the disk's ESP.
        pub credential: Zeroizing<Vec<u8>>,
    }

    impl fmt::Debug for Provision {
        /// Writes the length of the credential, and omits its bytes.
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            let credential = format!("{} bytes", self.credential.len());
            f.debug_struct("Provision")
                .field("credential", &credential)
                .finish()
        }
    }

    impl Schema for Provision {
        /// The schema that the derive would generate, with the credential as its bytes.
        const SCHEMA: &'static NamedType = &NamedType {
            name: "Provision",
            ty: &DataModelType::Struct(&[&NamedValue {
                name: "credential",
                ty: <Vec<u8>>::SCHEMA,
            }]),
        };
    }

    include!(concat!(env!("OUT_DIR"), "/infrastructure/machine.rs"));
}

/// `locket:infrastructure/bucket`: the object storage buckets that the services of hosts write to.
pub mod bucket {
    pub use super::types::{Bucket, BucketAccess, BucketHost, Writer};

    /// The kind of a bucket in a plan.
    pub const KIND: &str = "bucket";

    include!(concat!(env!("OUT_DIR"), "/infrastructure/bucket.rs"));
}

impl fmt::Display for Resource {
    /// Writes the kind, name and state of the resource, such as `machine cloud c4a-standard-1`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} {}", self.kind, self.name, self.state)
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
