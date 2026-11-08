//! protocol: the records the cluster's system runs on. The builder appends a [`Deploy`] per host,
//! the system that host should run and the closure that holds it, and each host appends a
//! [`Status`], the system it does run.
//!
//! Each record is a `log::Payload` on its topic, and encodes through `identity`'s `Format`: the
//! version, then postcard's encoding of the value.
//!
//! # Examples
//!
//! ```
//! use identity::Format;
//! use nix::{StorePath, System};
//! use protocol::Status;
//!
//! let toplevel: StorePath =
//!     "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-nixos-system-dev-3-26.11".parse()?;
//! let status = Status {
//!     system: System::from(toplevel),
//!     result: Ok(()),
//! };
//! assert_eq!(Status::decode(&status.encode())?, status);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use gix_hash::ObjectId;
use identity::{Format, Host, Id};
use log::Payload;
use nix::System;
use object::Closure;
use serde::{Deserialize, Serialize};

/// The system one host should run: the builder's record, one per host, of the system the infra
/// commit it built declares, and the closure in the object store that holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deploy {
    /// The host that runs the system.
    pub host: Id<Host>,
    /// The infra commit that declares the system, which the root signed.
    pub commit: ObjectId,
    /// The system.
    pub system: System,
    /// The system's closure, which pins every byte of it.
    pub closure: Closure,
}

impl Format for Deploy {
    const NAME: &'static str = "a deploy";
}

impl Payload for Deploy {
    const TOPIC: &'static str = "deploy";
}

/// The system a host runs: the host's record of the system it switched to, or the reason the
/// switch failed. Its author is the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The system the host switched to, or tried to.
    pub system: System,
    /// Whether the switch succeeded, or why it failed.
    pub result: Result<(), String>,
}

impl Format for Status {
    const NAME: &'static str = "a status";
}

impl Payload for Status {
    const TOPIC: &'static str = "status";
}
