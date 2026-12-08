//! The values of `locket:deploy/deploy`, as the command sends and reads them.
//!
//! `evaluate` returns what nix states of the locket's files: each host's system, as a
//! [`Derivation`], and what its modules require of the accounts; and each WebAssembly component's
//! derivation, its [`World`] and its `component.toml`. A component of the release has no
//! derivation: it is never built by a deploy. `build` copies each derivation's closure to
//! the cache and publishes it. Each type here is laid out as its WIT type is, so its postcard is
//! the value the kernel carries; a `list<tuple<string, T>>` is a map.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Name;
use crate::declaration::World;
use crate::nix::Derivation;
use crate::provider::{Bucket, Ports, Record};

/// What nix states of the locket's files: `evaluated`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evaluated {
    /// Each host with modules, by name.
    pub hosts: BTreeMap<Name, Host>,
    /// Each WebAssembly component `locket.toml` places, by name.
    pub components: BTreeMap<Name, Component>,
}

/// A host locket switches, as its modules evaluate: `host`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    /// The derivation of its system.
    pub system: Derivation,
    /// What its modules require of the accounts.
    pub requirements: Requirements,
}

/// What a host's modules require of the accounts, beside its machine: `requirements`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirements {
    /// The DNS names that resolve to the host's addresses.
    pub names: Vec<String>,
    /// The DNS records it needs beside those.
    pub records: Vec<Record>,
    /// The buckets it writes, by the component that provides each.
    pub buckets: BTreeMap<String, Vec<Bucket>>,
    /// The ports its firewall admits from anywhere.
    pub ports: Ports,
}

/// A WebAssembly component, as the flake that provides it states it: `component`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Component {
    /// The derivation whose output holds its `component.wasm`; `None` for a component of the
    /// release, which the `locket` command is installed with.
    pub derivation: Option<Derivation>,
    /// Its world, as its `world.wit` and `deps/` resolve.
    pub world: World,
    /// The text of its `component.toml`, which `manifest::Requirements` parses.
    pub requirements: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declaration::Platform;
    use crate::nix::StorePath;

    // A component crosses as the postcard of its WIT record: its derivation's case, path and
    // platform, its world's imports and exports, then its `component.toml`.
    #[test]
    fn a_component_is_laid_out_as_its_wit_record() {
        let component = Component {
            derivation: Some(Derivation {
                path: StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-site.drv".into()),
                platform: Platform::X86_64Linux,
            }),
            world: World {
                imports: vec!["a:b/c@1.0.0".into()],
                exports: Vec::new(),
            },
            requirements: "memory = \"1 MiB\"".into(),
        };
        let mut expected = vec![1];
        expected.extend(crate::encode(
            "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-site.drv",
        ));
        expected.push(1);
        expected.extend(crate::encode(&component.world.imports));
        expected.extend(crate::encode(&component.world.exports));
        expected.extend(crate::encode(&component.requirements));
        assert_eq!(crate::encode(&component), expected);
    }
}
