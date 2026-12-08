//! `locket:run@1` and `locket:switch@1`: what was built, and what each host runs.
//!
//! The declaration states derivations. `nix`, on a builder, realises each one that
//! [`Run`]'s topic does not hold built, copies its outputs to `blob`, and publishes the outcome.
//! `nixos` and `nix-darwin` wait for their host's system there, install it, switch, and publish
//! a [`Switch`].
//!
//! Store paths travel as blobs in two forms. A derivation's closure, which a builder needs to
//! realise it, is one blob in the format of `nix-store --export` ([`EXPORT`]). The closure of
//! what was built is a NAR per store path ([`NAR`]) and one blob that lists them ([`CLOSURE`]),
//! so a host fetches only the paths it lacks.

use std::collections::BTreeMap;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::Platform;
use crate::{Blob, Event};

/// The media type of a derivation's closure: the stream `nix-store --export` writes.
pub const EXPORT: &str = "application/vnd.locket.nix.export";

/// The media type of a store path's NAR.
pub const NAR: &str = "application/vnd.locket.nix.nar";

/// The media type of a built closure: postcard of its [`StorePath`]s, references first.
pub const CLOSURE: &str = "application/vnd.locket.nix.closure";

/// A derivation the declaration states.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Derivation {
    /// Its store path: `/nix/store/<digest>-<name>.drv`.
    pub path: String,
    /// The platform it builds on, its `system`: a builder of that platform realises it.
    pub platform: Platform,
    /// The closure of that path, as [`EXPORT`].
    pub closure: Blob,
}

/// A store path as nix's database describes it, with its NAR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct StorePath {
    /// The path: `/nix/store/<digest>-<name>`.
    pub path: String,
    /// Its NAR.
    pub nar: Blob,
    /// The SHA-256 of its NAR, which nix names it by.
    pub nar_hash: [u8; 32],
    /// The store paths it refers to.
    pub references: Vec<String>,
    /// The derivation that built it.
    pub deriver: Option<String>,
    /// Its content address, where it has one.
    pub content_address: Option<String>,
}

/// The state of a derivation's build. `nix` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Run {
    /// The derivation's store path.
    pub derivation: String,
    /// How far its build is.
    pub state: State,
}

/// How far a build is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum State {
    /// A builder is realising it.
    Building {
        /// The builder's host.
        host: String,
    },
    /// It is built, and its closure is in `blob`.
    Built {
        /// Each output's store path, by the output's name.
        outputs: BTreeMap<String, String>,
        /// The closure of the outputs, as [`CLOSURE`].
        closure: Blob,
        /// The NAR of each store path of the closure.
        nars: Vec<Blob>,
        /// The file `component.wasm` of the output `out`, where it holds one: the WebAssembly
        /// of a component the declaration names by this derivation.
        component: Option<Blob>,
    },
    /// Its build failed.
    Failed {
        /// The builder's host.
        host: String,
        /// The last lines of the build's log.
        reason: String,
    },
}

impl Event for Run {
    const TOPIC: &'static str = "locket:run@1";
    type Key = String;

    fn key(&self) -> String {
        self.derivation.clone()
    }

    fn blobs(&self) -> Vec<Blob> {
        match &self.state {
            State::Built { closure, nars, component, .. } => {
                nars.iter().chain([closure]).chain(component).cloned().collect()
            }
            State::Building { .. } | State::Failed { .. } => Vec::new(),
        }
    }
}

/// A host's switch to a system. `nixos` and `nix-darwin` publish it before they activate the
/// system, and again with its outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Switch {
    /// The host.
    pub host: String,
    /// The store path of the system it switches to.
    pub system: String,
    /// `None` while the switch is under way; `Some(Ok(()))` where the host runs `system`; why
    /// it runs the system it ran before otherwise.
    pub result: Option<Result<(), String>>,
}

impl Event for Switch {
    const TOPIC: &'static str = "locket:switch@1";
    type Key = String;

    fn key(&self) -> String {
        self.host.clone()
    }
}
