//! `locket:deploy@1`: the locket's files as a declaration. `deploy` handles it.
//!
//! An operator's `locket` process sends these in order, and between them sends each provider
//! the resources stated for it ([`provider`](crate::provider)):
//!
//! 1. [`Evaluate`](Request::Evaluate): the declaration, and the machines to make.
//! 2. [`Resources`](Request::Resources): given the machines as made, the records and buckets.
//! 3. [`Publish`](Request::Publish): the declaration, on its topic.
//!
//! `deploy` orchestrates no build and no switch: `nix`, `nixos` and every kernel follow the
//! declaration through the log.

use std::collections::BTreeMap;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::bucket::Bucket;
use crate::declaration::Declaration;
use crate::dns::Record;
use crate::machine::Machine;

/// A request of `deploy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Request {
    /// Evaluates the locket's files. Gets [`Response::Evaluated`].
    Evaluate,
    /// Returns what the declaration needs of the accounts, given its hosts' machines as their
    /// providers made them. Gets [`Response::Resources`].
    Resources {
        /// The declaration an [`Evaluate`](Request::Evaluate) returned.
        declaration: Box<Declaration>,
        /// Each machine as its provider made it, with its addresses.
        machines: Vec<Machine>,
    },
    /// Publishes the declaration. Gets [`Response::Published`].
    Publish(Box<Declaration>),
}

impl crate::Request for Request {
    const PACKAGE: &'static str = "locket:deploy@1";
    type Response = Response;
}

/// A response of `deploy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Response {
    /// What the files evaluate to.
    Evaluated {
        /// The declaration.
        declaration: Box<Declaration>,
        /// The machines stated, by the component that provides each.
        machines: BTreeMap<String, Vec<Machine>>,
    },
    /// What the declaration needs of the accounts.
    Resources {
        /// The DNS records stated, by the component that provides each.
        records: BTreeMap<String, Vec<Record>>,
        /// The buckets stated, by the component that provides each.
        buckets: BTreeMap<String, Vec<Bucket>>,
    },
    /// The offset the declaration was published at.
    Published(u64),
}
