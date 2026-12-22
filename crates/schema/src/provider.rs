//! The values of `locket:infrastructure`, generated from its WIT, and the request type of each
//! function of its interfaces.
//!
//! `locket:infrastructure/bucket` ([`bucket`]) takes the [`Account`] that a request targets, and its plan
//! and apply use [`Change`] and [`Outcome`], each describing a [`Resource`]: an object in an account, as
//! a plan shows it. A plan reads an account and returns the changes that would bring it in line with
//! the declaration; an apply plans again and applies the one consented change if the new plan still
//! contains it. It also returns what a bucket's writers need ([`bucket::Access`]).
//!
//! The values of every interface are defined in the package's interface `types` ([`types`]).
//! wit-bindgen generates them once here, with serde derives, and a component that exports an
//! interface reuses them through the `with` option of its bindings. The kernel carries each value
//! as its postcard encoding. The crate's build script generates the request type of each
//! function from the WIT.

use std::fmt;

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
