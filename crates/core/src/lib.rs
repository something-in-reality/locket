//! The types that the hosts of a locket sign, store and exchange, and the keys that sign them.
//!
//! - [`RootKey`] derives a [`LocketKey`], which derives the [`HostKey`] of each host.
//! - [`Signed`] is an encoded value with a signature. [`Signed::verify`] returns the value.
//! - [`Event`] is the record that the log stores under a [`Key`].
//! - [`Deployment`] is the desired state of a locket. [`accept`] decides whether a host follows it.
//!
//! This crate performs no input or output.

mod deployment;
mod event;
mod keys;
mod signed;
mod text;

pub use age::pq::{Identity, Recipient};
pub use deployment::{
    Accepted, Deployment, Member, Members, Namespace, Rejected, RemoteId, accept,
};
pub use event::{Digest, Entry, Event, Key, Position};
pub use iroh_base::{PublicKey, SecretKey, Signature};
pub use jiff::Timestamp;
pub use keys::{HostKey, LocketKey, RootKey};
pub use serde_json::Value as Json;
pub use signed::{Signable, Signed, SignedError, Verified};
pub use text::{AppName, HostName, LocketName, ParseError, Prefix, StorePath};
