//! What a declaration has one controller make ([`Part`]), and what that says it would do ([`Plan`]): the types of
//! `locket:controller`.
//!
//! A provider's part is what the files say of its accounts, for one version of the provider alone. That of a component which
//! builds or switches the hosts' systems is made of those, and a component of any version reads it: a field that is
//! missing says less, never more.

use std::collections::BTreeMap;

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::{DisplayFromStr, serde_as};

use crate::declaration::{Builder, Declaration, Places, System};
use crate::nix::{BUILDER, Boots, NIX_DARWIN, NIXOS, PublicKey, SYSTEM};
use crate::resource::{self, At, Stage};
use crate::{Error, Name, Result};

include!(concat!(env!("OUT_DIR"), "/controller/resources.rs"));
include!(concat!(env!("OUT_DIR"), "/controller/look.rs"));

/// The `part` of `locket:controller/types`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Part {
    pub serial: u64,
    /// Tells the declaration from another of the same serial.
    pub digest: Vec<u8>,
    /// The version of the component that it is written for, or `None` for one that reads the part of any version.
    pub version: Option<String>,
    /// A [`Places`], as JSON.
    pub places: String,
    /// Each resource, as `<place>/<name>`, that may lose what cannot be made again.
    pub losing: Vec<String>,
}

impl Part {
    /// Returns whether a component of `version` makes the part.
    #[must_use]
    pub fn is_for(&self, version: &str) -> bool {
        self.version.as_ref().is_none_or(|own| own == version)
    }

    /// Returns the resources of each place, by name, with their settings.
    pub fn resources(&self) -> Result<Places> {
        serde_json::from_str(&self.places)
            .map_err(|error| Error::Reject(format!("the part does not decode: {error}")))
    }
}

/// The `plan` of `locket:controller/types`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Plan {
    pub changes: Vec<Change>,
    /// Why resources are missing from `changes`, if any are.
    pub lacks: Option<Error>,
}

/// The `change` of `locket:controller/types`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Change {
    pub place: String,
    pub name: String,
    /// As JSON.
    pub was: Option<String>,
    /// As JSON.
    pub to: Option<String>,
    pub loses: Option<String>,
    pub restarts: Option<String>,
    pub outcome: Outcome,
}

/// The `outcome` of `locket:controller/types`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Outcome {
    Settled,
    Makes,
    Failing(String),
    Refused(String),
}

impl Change {
    /// Returns what the controller does about the resource `at`, as `stage` says it.
    #[must_use]
    pub fn new(at: At, stage: Stage) -> Change {
        let (change, outcome) = match stage {
            Stage::Settled => (resource::Change::default(), Outcome::Settled),
            Stage::Unknown => (
                resource::Change::default(),
                Outcome::Failing("it is of a later release".to_owned()),
            ),
            Stage::Making { change } => (change, Outcome::Makes),
            Stage::Failing { change, why } => (change, Outcome::Failing(why)),
            Stage::Refused { change, why } => (change, Outcome::Refused(why)),
        };
        Change {
            place: at.place,
            name: at.name,
            was: change.from,
            to: change.to,
            loses: change.loses,
            restarts: change.restarts,
            outcome,
        }
    }
}

impl From<Change> for (At, Stage) {
    fn from(change: Change) -> (At, Stage) {
        let at = At {
            place: change.place,
            name: change.name,
        };
        let made = resource::Change {
            from: change.was,
            to: change.to,
            loses: change.loses,
            restarts: change.restarts,
        };
        let stage = match change.outcome {
            Outcome::Settled => Stage::Settled,
            Outcome::Makes => Stage::Making { change: made },
            Outcome::Failing(why) => Stage::Failing { change: made, why },
            Outcome::Refused(why) => Stage::Refused { change: made, why },
        };
        (at, stage)
    }
}

/// The settings of the resource [`SYSTEM`] of a host, whose part has it for the component that switches the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub system: System,
    /// What the system boots, or `None` for a Mac's.
    pub boots: Option<Boots>,
    /// Whether the host builds it itself, from a derivation that the builder keeps.
    pub own: bool,
    /// The builder's resource that is the build, or its derivation.
    pub resource: String,
    pub builder: Builder,
}

/// The settings of a resource of the builder's: a host's system that it builds, `system <host>`, or its derivation, which it
/// keeps for the host to build, `derivation <host>`.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    pub system: System,
    /// The key that signs it.
    #[serde_as(as = "DisplayFromStr")]
    pub key: PublicKey,
}

/// What the name of a resource begins with that is a file of a host's secrets, `file <path>`.
pub const FILE: &str = "file ";

/// What the name of a resource of the builder's begins with that is a system's derivation.
pub const DERIVATION: &str = "derivation ";

impl Declaration {
    /// Returns what the declaration has `component` make on `host`. Its digest is the envelope's to say.
    #[must_use]
    pub fn part(&self, component: &Name, host: &Name) -> Part {
        let made = self.resources.get(component);
        let places = match component {
            it if *it == BUILDER => self.builds(),
            it if [NIXOS, NIX_DARWIN].contains(it) => self.switches(component, host),
            _ => made.map(|made| made.places.clone()).unwrap_or_default(),
        };
        let version = made.map(|made| made.versions.get(host).map(ToString::to_string));
        let losing = self.losing.iter().filter(|key| {
            let own = (&key.host, &key.controller);
            own == (host, component)
        });
        let losing = losing.filter_map(|key| {
            let At { place, name } = key.resource.as_ref()?;
            Some(format!("{place}/{name}"))
        });
        Part {
            serial: self.serial,
            digest: Vec::new(),
            // No version equals that of a host on which the declaration has none.
            version: version.map(Option::unwrap_or_default),
            places: json!(places).to_string(),
            losing: losing.collect(),
        }
    }

    /// Returns the system of each host that the builder builds, or the derivation of that of each other.
    fn builds(&self) -> Places {
        let builds = self.systems().into_iter().map(|(host, system)| {
            let key = self.builder.key.clone();
            (self.built(&host), json!(Build { system, key }))
        });
        [(self.builder.host.to_string(), builds.collect())].into()
    }

    /// Returns the name of the builder's resource from which `host` has its system.
    fn built(&self, host: &Name) -> String {
        match self.builds_own(host) {
            true => format!("{DERIVATION}{host}"),
            false => format!("{SYSTEM} {host}"),
        }
    }

    /// Returns the system of `host`, and each sealed file that `component` places there.
    fn switches(&self, component: &Name, host: &Name) -> Places {
        let declared = self.hosts.get(host);
        let system = declared.and_then(|declared| {
            Some(Target {
                system: declared.system.clone()?,
                boots: declared.boots.clone(),
                own: self.builds_own(host),
                resource: self.built(host),
                builder: self.builder.clone(),
            })
        });
        let system = system.map(|system| (SYSTEM.to_owned(), json!(system)));
        let placer = self.components.get(component).into_iter();
        let sealed = placer.flat_map(|placer| &placer.sealed);
        let sealed = sealed.filter(|(_, item)| item.0.contains_key(host));
        let files = sealed.map(|(path, _)| (format!("{FILE}{path}"), Value::Null));
        let resources: BTreeMap<_, _> = system.into_iter().chain(files).collect();
        [(host.to_string(), resources)].into()
    }
}
