//! What a declaration has one controller make ([`Part`]), and what that says it would do ([`Plan`]): the types of
//! `locket:controller`.
//!
//! A provider's part is what the files say of its accounts, for one version of the provider alone. That of a component which
//! builds or switches the hosts' systems is made of those, and a component of any version reads it: a field that is
//! missing says less, never more.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serde_with::base64::Base64;
use serde_with::{DisplayFromStr, serde_as};

use crate::declaration::{Builder, Declaration, Places, System};
use crate::nix::{BUILDER, Boots, NIX_DARWIN, NIXOS, PublicKey, SYSTEM};
use crate::resource::{At, Resource};
use crate::{Error, Name, Result, known};

include!(concat!(env!("OUT_DIR"), "/controller/resources.rs"));
include!(concat!(env!("OUT_DIR"), "/controller/look.rs"));

/// What a declaration has one component make, as `locket:controller/resources` answers it.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    pub serial: u64,
    /// Tells the declaration from another of the same serial.
    #[serde_as(as = "Base64")]
    pub digest: Vec<u8>,
    /// The version of the component that it is written for, or `None` where the declaration has the component
    /// on no such host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Whether a component of any version makes it.
    #[serde(default)]
    pub any: bool,
    /// The resources of each place, by name, with their settings.
    #[serde(default)]
    pub places: Places,
    /// Each resource, as `<place>/<name>`, that may lose what cannot be made again.
    #[serde(default)]
    pub losing: Vec<String>,
}

impl Part {
    /// Returns whether a component of `version` makes the part.
    #[must_use]
    pub fn is_for(&self, version: &str) -> bool {
        self.any || self.version.as_deref() == Some(version)
    }
}

/// What a controller would do, as `locket:controller/look` answers it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// Each resource as the controller would first publish it.
    pub resources: Vec<Resource>,
    /// Why some are missing from `resources`, if any are, which an answer says either way.
    #[serde(deserialize_with = "Option::deserialize")]
    pub lacks: Option<Error>,
}

/// Returns `value`, a [`Part`] or a [`Plan`], as the text that `locket:controller` has for it.
#[must_use]
pub fn written(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("each key of it is a text")
}

/// Returns the [`Part`] or the [`Plan`] that `text` is, without the fields that this release does not know.
pub fn read<T: DeserializeOwned>(text: &str) -> Result<T> {
    let read = serde_json::from_str(text);
    read.map_err(|error| {
        Error::Reject(format!("the text of a controller does not decode: {error}"))
    })
}

/// The settings of the resource [`SYSTEM`] of a host, whose part has it for the component that switches the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub system: System,
    /// What the system boots, or `None` for a Mac's.
    #[serde(default, deserialize_with = "known::one")]
    pub boots: Option<Boots>,
    /// Whether the host builds it itself, from a derivation that the builder keeps.
    pub own: bool,
    /// The builder's resource that is the build, or its derivation.
    pub resource: String,
    /// `None` where nobody builds.
    pub builder: Option<Builder>,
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
        let version = made.and_then(|made| made.versions.get(host));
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
            version: version.map(ToString::to_string),
            any: made.is_none(),
            places,
            losing: losing.collect(),
        }
    }

    /// Returns the system of each host that the builder builds, or the derivation of that of each other.
    fn builds(&self) -> Places {
        let Some(Builder { host: builder, key }) = &self.builder else {
            return Places::new();
        };
        let builds = self.systems().into_iter().map(|(host, system)| {
            let key = key.clone();
            (self.built(&host), json!(Build { system, key }))
        });
        [(builder.to_string(), builds.collect())].into()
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

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;
    use crate::test::{CLOUD, LAPTOP, filled, shape};

    #[test]
    fn a_part_that_lacks_a_field_lets_its_component_do_less_or_is_not_read() {
        let part = Part {
            serial: 2,
            digest: vec![7],
            version: Some("one".to_owned()),
            any: false,
            places: [(
                "acme".to_owned(),
                [("record a A".to_owned(), json!([]))].into(),
            )]
            .into(),
            losing: vec!["acme/record b A".to_owned()],
        };
        let whole = json!(part);
        let without = |field: &str| {
            let mut part = whole.clone();
            part.as_object_mut().expect("an object").remove(field);
            read::<Part>(&part.to_string())
        };
        for field in ["serial", "digest"] {
            assert!(without(field).is_err(), "{field}");
        }
        assert!(!without("version").expect("a part").is_for("one"));
        assert!(without("places").expect("a part").places.is_empty());
        assert!(without("losing").expect("a part").losing.is_empty());
        let any = Part {
            any: true,
            ..part.clone()
        };
        assert!(any.is_for("two"));
        assert_eq!(without("any"), Ok(part.clone()));
        let mut later = whole.clone();
        later["another"] = json!({ "of": "a later release" });
        assert_eq!(read(&later.to_string()), Ok(part));
        assert!(read::<Plan>(r#"{"resources":[]}"#).is_err());
    }

    // The command of a later release tells controllers of this one these, before it installs theirs. A field
    // may be added, and none that they need.
    #[test]
    fn the_shape_of_what_builds_and_switches_a_system() {
        let declaration = filled();
        let resources = |component: &Name, host: &Name| {
            let part = declaration.part(component, host);
            let mut places = part.places;
            places.pop_first().expect("a place").1
        };
        let target = resources(&NIXOS, &CLOUD).remove(SYSTEM).expect("a system");
        let target: Target = serde_json::from_value(target).expect("a target");
        let builder = &declaration.builder.as_ref().expect("a builder").host;
        let mut builds = resources(&BUILDER, builder);
        let build = builds.remove(&format!("{DERIVATION}{LAPTOP}"));
        let build: Build = serde_json::from_value(build.expect("a build")).expect("a build");
        expect![[r#"
            {"boots":{"fstab":"/dev/vda / ext4","initrd":"/nix/store/initrd","kernel":"/nix/store/linux","kernelParams":["quiet"]},"builder":{"host":"vm","key":"test-vm:Nnyqx9y/EP+snYnG3mgzrAhzwkoqGSIiIRikjj9tuIs="},"own":false,"resource":"system cloud","system":{"derivation":"/nix/store/3j66va3v1jai8v16s7jh0hr3y56ryh5m-system-cloud-1.drv","path":"/nix/store/kp4aprva622n91mjpqfanb6d32wamv47-system-cloud-1"}}
              needs .builder.host .builder.key .own .resource .system .system.derivation .system.path
            {"key":"test-vm:Nnyqx9y/EP+snYnG3mgzrAhzwkoqGSIiIRikjj9tuIs=","system":{"derivation":"/nix/store/pc38ikzx72b0vzymvh9f7qv9nxpca5q1-system-laptop-1.drv","path":"/nix/store/z7asrw9nsykr0jl7ahp73ii7pkv8h4bl-system-laptop-1"}}
              needs .key .system .system.derivation .system.path
        "#]].assert_eq(&[shape(&target), shape(&build)].concat());
    }
}
