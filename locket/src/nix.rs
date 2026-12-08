//! nix's topics: what to build, what was built, nix's binary cache, and each host's switch.
//!
//! `deploy` publishes each [`Derivation`] the declaration needs. `nix`, on a builder of its
//! platform, claims it with a conditional [`Run`], realises it, copies the outputs to the cache,
//! and publishes the outcome. The cache is `nix-cache`'s: a NAR is an object of the container
//! [`NAR`], and a narinfo an event ([`Narinfo`]). `nixos` and `nix-darwin` switch their host to
//! the system the declaration names and publish each stage ([`Switch`]).

use std::fmt;
use std::str::FromStr;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::blob::Object;
use crate::declaration::Platform;
use crate::{Error, Event, Result, Topic};

/// The container of nix's binary cache's NARs, by file name, as a narinfo's `URL` names each.
/// `nix-cache` writes it.
pub const NAR: Topic = Topic::from_static("locket:nar@1");

/// A store path: `/nix/store/<digest>-<name>`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct StorePath(pub String);

impl StorePath {
    /// Returns its hash part: the `<digest>` of `/nix/store/<digest>-<name>`, which a narinfo is
    /// keyed by; empty for a path that is not of `/nix/store`.
    pub fn hash_part(&self) -> &str {
        let name = self.0.strip_prefix("/nix/store/").unwrap_or_default();
        name.split_once('-').map_or(name, |(digest, _)| digest)
    }
}

impl fmt::Display for StorePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for StorePath {
    type Err = Error;

    /// Parses a path of a store object: `/nix/store/` and one name.
    fn from_str(s: &str) -> Result<StorePath> {
        let named = |name: &str| !name.is_empty() && !name.contains('/');
        if s.strip_prefix("/nix/store/").is_some_and(named) {
            Ok(StorePath(s.into()))
        } else {
            Err(Error::Reject(format!("invalid store path `{s}`")))
        }
    }
}

/// A derivation to realise. `deploy` publishes it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Derivation {
    /// Its store path: `/nix/store/<digest>-<name>.drv`.
    pub path: StorePath,
    /// The platform it builds on, its `system`: a builder of that platform realises it.
    pub platform: Platform,
}

impl Event for Derivation {
    const TOPIC: Topic = Topic::from_static("locket:derivation@1");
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
        /// The file `component.wasm` of the output `out`, where it holds one, as `nix` wrote it
        /// to the container [`COMPONENT`](crate::blob::COMPONENT): the WebAssembly of a component
        /// the declaration names by this derivation.
        component: Option<Object>,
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
    const TOPIC: Topic = Topic::from_static("locket:run@1");
    type Key = StorePath;

    fn key(&self) -> StorePath {
        self.derivation.clone()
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
    const TOPIC: Topic = Topic::from_static("locket:narinfo@1");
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
    const TOPIC: Topic = Topic::from_static("locket:switch@1");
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
    /// The host reboots into the system, which changes its kernel or a filesystem.
    Rebooting {
        /// The boot the host reboots from: Linux's `/proc/sys/kernel/random/boot_id`.
        boot_id: String,
    },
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
    fn a_store_path_is_written_and_parsed() {
        let path = "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-hello-2.12.drv";
        assert_eq!(
            path.parse::<StorePath>().map(|path| path.to_string()),
            Ok(path.into())
        );
        for invalid in ["hello", "/nix/store/", "/nix/store/a/b"] {
            assert!(invalid.parse::<StorePath>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn a_store_path_s_hash_part_is_the_digest_before_its_name() {
        let path = StorePath("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-hello-2.12.drv".into());
        assert_eq!(path.hash_part(), "0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx");
        assert_eq!(StorePath("hello".into()).hash_part(), "");
    }

    #[test]
    fn schemas() {
        expect![[r#"
            StorePath 97b293b607ff250a
            Derivation 607eac3b48d015f2
            Run eedec146de8e2252
            State 73a19891813bcf3f
            Narinfo b17366327f980d9a
            Switch efec93ee1ab3bbe1
            Stage 18e31af99d729afd
        "#]]
        .assert_eq(&schemas!(
            StorePath, Derivation, Run, State, Narinfo, Switch, Stage
        ));
    }
}
