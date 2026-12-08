//! nix's topics: what to build, what was built, nix's binary cache, and each host's switch.
//!
//! `deploy` publishes each [`Derivation`] the declaration needs. `nix`, on a builder of its
//! platform, claims it with a conditional [`Run`], realises it, copies the outputs to the cache,
//! and publishes the outcome. The cache is `nix-cache`'s: a NAR is a blob ([`Nar`]) and a
//! narinfo an event ([`Narinfo`]). `nixos` and `nix-darwin` switch their host to the system the
//! declaration names and publish each stage ([`Switch`]).

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::declaration::Platform;
use crate::{Blob, Event};

/// A store path: `/nix/store/<digest>-<name>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct StorePath(pub String);

/// A derivation to realise. `deploy` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Derivation {
    /// Its store path: `/nix/store/<digest>-<name>.drv`.
    pub path: StorePath,
    /// The platform it builds on, its `system`: a builder of that platform realises it.
    pub platform: Platform,
}

impl Event for Derivation {
    const TOPIC: &'static str = "locket:derivation@1";
    type Key = StorePath;

    fn key(&self) -> StorePath {
        self.path.clone()
    }
}

/// The state of a derivation's build. `nix` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Run {
    /// The derivation's store path.
    pub derivation: StorePath,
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
        /// How many derivations of its closure the builder has realised.
        built: u64,
        /// The newest line of the build's log.
        line: String,
    },
    /// It is built, and its outputs are in the cache.
    Built {
        /// Its outputs' store paths.
        outputs: Vec<StorePath>,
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
    type Key = StorePath;

    fn key(&self) -> StorePath {
        self.derivation.clone()
    }

    fn blobs(&self) -> Vec<Blob> {
        match &self.state {
            State::Built { component, .. } => component.iter().cloned().collect(),
            State::Building { .. } | State::Failed { .. } => Vec::new(),
        }
    }
}

/// A NAR of nix's binary cache. `nix-cache` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Nar {
    /// Its file name in the cache, as a narinfo's `URL` names it.
    pub name: String,
    /// Its content.
    pub blob: Blob,
}

impl Event for Nar {
    const TOPIC: &'static str = "locket:nar@1";
    type Key = String;

    fn key(&self) -> String {
        self.name.clone()
    }

    fn blobs(&self) -> Vec<Blob> {
        vec![self.blob.clone()]
    }
}

/// A narinfo of nix's binary cache. `nix-cache` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Narinfo {
    /// The hash part of its store path: its `<digest>`.
    pub hash: String,
    /// The narinfo.
    pub text: String,
}

impl Event for Narinfo {
    const TOPIC: &'static str = "locket:narinfo@1";
    type Key = String;

    fn key(&self) -> String {
        self.hash.clone()
    }
}

/// A host's switch to a system. `nixos` and `nix-darwin` publish it at each stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Switch {
    /// The host.
    pub host: String,
    /// The system it switches to.
    pub system: StorePath,
    /// How far the switch is.
    pub stage: Stage,
}

impl Event for Switch {
    const TOPIC: &'static str = "locket:switch@1";
    type Key = String;

    fn key(&self) -> String {
        self.host.clone()
    }
}

/// How far a switch is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Stage {
    /// The host substitutes the system from the cache.
    Substituting,
    /// The host activates the system.
    Switching,
    /// The host waits for the switch to be confirmed, and reverts it where it is not.
    Confirming,
    /// The switch ended: `Ok` where the host runs the system, or why it runs the one before.
    Done(Result<(), String>),
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            StorePath 97b293b607ff250a
            Derivation 607eac3b48d015f2
            Run 8a9607be6afe9304
            State 15e760241c05ba56
            Nar fe39b52245aa5973
            Narinfo b17366327f980d9a
            Switch f46592dd59dbae14
            Stage a32c72b94a686b1d
        "#]].assert_eq(&schemas!(
            StorePath, Derivation, Run, State, Nar, Narinfo, Switch, Stage,
        ));
    }
}
