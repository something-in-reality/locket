//! `locket:machine@1`: the machines hosts run on. `google-cloud` and `hypervisor` handle it.

use std::collections::BTreeMap;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::Blob;
use crate::declaration::Platform;
use crate::provider::Resource;

/// A host's machine.
///
/// A provider makes it from the image, with the credential where the image's kernel reads it:
/// the machine boots as the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Machine {
    /// The host's name.
    pub host: String,
    /// The host's platform.
    pub platform: Platform,
    /// The provider's settings for it, as `locket.toml` states them.
    pub settings: BTreeMap<String, String>,
    /// The image its disk is made from: NixOS and the kernel.
    pub image: Blob,
    /// The host's credential, sealed to nothing: it leaves the operator's process only inside
    /// the machine.
    pub credential: Vec<u8>,
    /// The addresses the account assigned it. Empty in what is stated.
    pub addresses: Vec<String>,
    /// The ports its firewall admits from anywhere: those its modules open, and each its
    /// components' grants listen on.
    pub ports: Ports,
}

/// The ports a machine admits from anywhere, by protocol.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Ports {
    /// The TCP ports.
    pub tcp: Vec<u16>,
    /// The UDP ports.
    pub udp: Vec<u16>,
}

impl Resource for Machine {
    const PACKAGE: &'static str = "locket:machine@1";
}
