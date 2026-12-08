//! `locket:machine@1`: the machines hosts run on. `google-cloud` and `hypervisor` handle it.

use std::collections::BTreeMap;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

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
    /// The file name of the image its disk is made from, in the provider's `images` directory:
    /// NixOS, the kernel and the components of its release.
    pub image: String,
    /// The host's credential, sealed to nothing: it leaves the process of the host that makes
    /// the machine only inside the machine.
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

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Machine 087acbf815e864db
            Ports 74f31a34ee88ce01
        "#]].assert_eq(&schemas!(Machine, Ports));
    }
}
