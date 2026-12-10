//! A component's `component.toml`: what it requires, and, for a component of locket's release,
//! where it runs and its settings.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use bytesize::ByteSize;
use schema::declaration::{Grants, Platform, Sockets, World};
use schema::{Name, Retention, TopicName};
use serde::Deserialize;
use serde::de::{self, Deserializer};
use serde_with::{DeserializeFromStr, DisplayFromStr, serde_as};

use crate::{Error, Role, parse};

/// A component's `component.toml`.
///
/// ```toml
/// memory = "64 MiB"
/// runs = ["nixos", "darwin", "command"]   # a component of locket's release alone
///
/// [settings]                              # values, each a string
/// port = "5000"
///
/// [grants]
/// filesystem = { "/var/lib/site" = "read", "uploads" = "write" }
/// state = true
/// sockets = { listen = [8080], loopback = ["port"], connect = ["127.0.0.1:5432"] }
/// http = ["api.example.org"]
/// proc = ["git"]
/// key = true
/// topics = { "verify:proof" = ["read", "watch"], "verify:request" = ["produce"] }
/// containers = { "verify:proofs" = "read" }
///
/// [topics."verify:request"]               # a topic this component produces
/// retention = "30 days"                   # a period, or `forever`; or `compact = true`
/// ```
///
/// A `filesystem` grant names a path, or a setting in place of one: the directory the setting
/// holds. A port of `sockets`' `listen` and `loopback` is a number, or the name of a setting that
/// holds one ([`Port`]).
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    /// The most memory an instance of it holds, in bytes, stated as a size: `64 MiB`.
    #[serde(deserialize_with = "memory")]
    pub memory: u64,
    /// Where a component of locket's release runs; none for an app, which `locket.toml` places.
    #[serde(default)]
    pub runs: BTreeSet<Place>,
    /// Its settings, each a value.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    /// What its imports reach, as the file states it: [`Component::grants`] resolves the
    /// settings it names.
    #[serde(default)]
    pub grants: Grants<Port>,
    /// Each topic it produces, and what the topic keeps.
    #[serde(default, deserialize_with = "topics")]
    pub topics: BTreeMap<TopicName, Retention>,
}

/// Where a component of locket's release runs: on each host of a class or a role, on each host
/// whose modules serve a hostname, or in the command's kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr)]
pub enum Place {
    /// Each host of the class.
    Class(Class),
    /// Each host of the role.
    Role(Role),
    /// The command's kernel.
    Command,
    /// The command's kernel, where `accounts/<component>/` states an account.
    Account,
    /// Each host whose modules serve a hostname on a port: `locket.hostnames`.
    Hostnames,
}

impl FromStr for Place {
    type Err = Error;

    /// Parses a class, a role, `command` or `account`.
    fn from_str(text: &str) -> Result<Place, Error> {
        match text {
            "command" => Ok(Place::Command),
            "account" => Ok(Place::Account),
            "hostnames" => Ok(Place::Hostnames),
            _ => text
                .parse()
                .map(Place::Class)
                .or_else(|_| text.parse().map(Place::Role))
                .map_err(|_| {
                    Error::Grammar(format!(
                        "expected `nixos`, `darwin`, `log`, `object`, `builder`, `edge`, \
                         `hostnames`, `command` or `account`, found `{text}`"
                    ))
                }),
        }
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Place::Class(class) => class.fmt(f),
            Place::Role(role) => role.fmt(f),
            Place::Command => f.write_str("command"),
            Place::Account => f.write_str("account"),
            Place::Hostnames => f.write_str("hostnames"),
        }
    }
}

/// The class of a host's system, by its platform: NixOS or nix-darwin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// `nixos`.
    Nixos,
    /// `darwin`.
    Darwin,
}

impl From<Platform> for Class {
    /// Returns the class of the systems of `platform`.
    fn from(platform: Platform) -> Class {
        match platform {
            Platform::Aarch64Linux | Platform::X86_64Linux => Class::Nixos,
            Platform::Aarch64Darwin => Class::Darwin,
        }
    }
}

impl FromStr for Class {
    type Err = Error;

    fn from_str(text: &str) -> Result<Class, Error> {
        match text {
            "nixos" => Ok(Class::Nixos),
            "darwin" => Ok(Class::Darwin),
            _ => Err(Error::Grammar(format!(
                "expected `nixos` or `darwin`, found `{text}`"
            ))),
        }
    }
}

impl fmt::Display for Class {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Class::Nixos => "nixos",
            Class::Darwin => "darwin",
        })
    }
}

/// A port of a `sockets` grant as `component.toml` states it: a number, or the name of a setting
/// that holds one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Port {
    /// The port.
    Number(u16),
    /// The setting that holds the port.
    Setting(String),
}

impl<'de> Deserialize<'de> for Port {
    /// Reads a port as its number, or as the name of its setting.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Port, D::Error> {
        /// Reads a port's number or its setting's name.
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = Port;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a port, or the name of a setting that holds one")
            }

            fn visit_i64<E: de::Error>(self, port: i64) -> Result<Port, E> {
                let port = u16::try_from(port)
                    .map_err(|_| E::custom(format!("expected a port, found {port}")))?;
                Ok(Port::Number(port))
            }

            fn visit_u64<E: de::Error>(self, port: u64) -> Result<Port, E> {
                let port = u16::try_from(port)
                    .map_err(|_| E::custom(format!("expected a port, found {port}")))?;
                Ok(Port::Number(port))
            }

            fn visit_str<E: de::Error>(self, setting: &str) -> Result<Port, E> {
                Ok(Port::Setting(setting.to_owned()))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// What a component's source states of it: its world, from its `world.wit`, and its
/// `component.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stated {
    /// Its world.
    pub world: World,
    /// Its `component.toml`.
    pub component: Component,
}

impl Component {
    /// The file's name beside a component's `world.wit`.
    pub const FILE: &'static str = "component.toml";

    /// The memory of an app whose flake has no `component.toml`.
    pub const MEMORY: u64 = 64 << 20;

    /// Returns what an app whose flake has no `component.toml` requires: [`Component::MEMORY`],
    /// and no grant, setting or topic.
    #[must_use]
    pub fn unstated() -> Component {
        Component {
            memory: Component::MEMORY,
            runs: BTreeSet::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            topics: BTreeMap::new(),
        }
    }

    /// Returns the grants of the component `component`, whose settings are `settings`: each
    /// `filesystem` grant that names a setting in place of a path granted the directory the
    /// setting holds, and each port of [`sockets`](Component::sockets) the port it states.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unset`] for a setting a grant names that `settings` lacks, and
    /// [`Error::Port`] for a port's setting that holds no port.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::collections::BTreeMap;
    ///
    /// use schema::Name;
    /// use locket_manifest::Component;
    ///
    /// let component: Component =
    ///     "memory = \"1 MiB\"\n[grants]\nfilesystem = { \"guests\" = \"write\" }\n".parse()?;
    /// let settings = BTreeMap::from([("guests".to_owned(), "/var/lib/guests".to_owned())]);
    /// let grants = component.grants(&Name::from_static("hypervisor"), &settings)?;
    /// assert!(grants.filesystem.contains_key("/var/lib/guests"));
    /// # Ok::<(), locket_manifest::Error>(())
    /// ```
    pub fn grants(
        &self,
        component: &Name,
        settings: &BTreeMap<String, String>,
    ) -> Result<Grants, Error> {
        let mut filesystem = BTreeMap::new();
        for (path, &mode) in &self.grants.filesystem {
            let path = if path.starts_with('/') {
                path.clone()
            } else {
                value(component, settings, path)?.to_owned()
            };
            filesystem.insert(path, mode);
        }
        let grants = &self.grants;
        Ok(Grants {
            filesystem,
            state: grants.state,
            sockets: self.sockets(component, settings)?,
            http: grants.http.clone(),
            proc: grants.proc.clone(),
            key: grants.key,
            audiences: grants.audiences.clone(),
            topics: grants.topics.clone(),
            containers: grants.containers.clone(),
        })
    }

    /// Returns what the `sockets` grant of the component `component`, whose settings are
    /// `settings`, reaches: each port as it states it, or as the setting it names holds it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unset`] for a setting a port names that `settings` lacks, and
    /// [`Error::Port`] for one that holds no port.
    pub fn sockets(
        &self,
        component: &Name,
        settings: &BTreeMap<String, String>,
    ) -> Result<Sockets, Error> {
        let ports = |ports: &[Port]| -> Result<Vec<u16>, Error> {
            let port = |port: &Port| match port {
                Port::Number(port) => Ok(*port),
                Port::Setting(name) => {
                    let held = value(component, settings, name)?;
                    held.parse().map_err(|_| Error::Port {
                        component: component.clone(),
                        setting: name.clone(),
                        value: held.to_owned(),
                    })
                }
            };
            ports.iter().map(port).collect()
        };
        let stated = &self.grants.sockets;
        Ok(Sockets {
            listen: ports(&stated.listen)?,
            loopback: ports(&stated.loopback)?,
            connect: stated.connect.clone(),
            hostnames: stated.hostnames,
        })
    }
}

impl FromStr for Component {
    type Err = Error;

    /// Parses the text of a `component.toml`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Syntax`] for text that is not TOML, and [`Error::Value`] naming the first
    /// key whose value the grammar refuses or that the file does not know.
    ///
    /// # Examples
    ///
    /// ```
    /// use locket_manifest::Component;
    ///
    /// let component: Component = "memory = \"64 MiB\"\n[grants]\nproc = [\"git\"]\n".parse()?;
    /// assert_eq!(component.memory, 64 << 20);
    /// # Ok::<(), locket_manifest::Error>(())
    /// ```
    fn from_str(text: &str) -> Result<Component, Error> {
        parse(text, Component::FILE)
    }
}

/// Returns the value of the setting `name` of the component `component`, whose settings are
/// `settings`, which a grant names.
fn value<'a>(
    component: &Name,
    settings: &'a BTreeMap<String, String>,
    name: &str,
) -> Result<&'a str, Error> {
    let value = settings.get(name).ok_or_else(|| Error::Unset {
        component: component.clone(),
        setting: name.to_owned(),
    });
    value.map(String::as_str)
}

/// Reads a component's `memory`: a size, in bytes.
fn memory<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let text = String::deserialize(deserializer)?;
    let size = text
        .parse::<ByteSize>()
        .map_err(|_| de::Error::custom(format!("expected a size, as `64 MiB`, found `{text}`")))?;
    Ok(size.as_u64())
}

/// Reads a component's `topics`: each topic it produces, and its retention: `retention`, a
/// period or `forever`, or `compact = true`, one of the two.
fn topics<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<TopicName, Retention>, D::Error> {
    /// A topic as the file states it.
    #[serde_as]
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Produced {
        #[serde_as(as = "Option<DisplayFromStr>")]
        #[serde(default)]
        retention: Option<Retention>,
        #[serde(default)]
        compact: bool,
    }

    let topics = BTreeMap::<TopicName, Produced>::deserialize(deserializer)?;
    topics
        .into_iter()
        .map(
            |(topic, produced)| match (produced.retention, produced.compact) {
                (Some(retention), false) => Ok((topic, retention)),
                (None, true) => Ok((topic, Retention::Compact)),
                _ => Err(de::Error::custom(format!(
                    "topic `{topic}` states one of `retention` and `compact = true`"
                ))),
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use schema::declaration::{Mode, Use};

    use super::*;

    /// `component.toml` as the design states it.
    const COMPONENT: &str = r#"
        memory = "64 MiB"
        runs = ["nixos", "edge", "command"]

        [settings]
        port = "5000"

        [grants]
        filesystem = { "/var/lib/site" = "read" }
        state = true
        sockets = { listen = [8080], loopback = ["port"], connect = ["127.0.0.1:5432"], hostnames = true }
        http = ["api.example.org"]
        proc = ["git"]
        key = true
        topics = { "verify:proof" = ["read", "watch"], "verify:request" = ["produce"] }
        containers = { "verify:proofs" = "read" }

        [topics."verify:request"]
        retention = "30 days"
    "#;

    fn topic(text: &str) -> TopicName {
        text.parse().expect("a topic")
    }

    #[test]
    fn component_toml_parses_to_what_it_states() {
        let uses = |uses: &[Use]| uses.iter().copied().collect::<BTreeSet<Use>>();
        let grants = Grants {
            filesystem: [("/var/lib/site".into(), Mode::Read)].into(),
            state: true,
            sockets: Sockets {
                listen: vec![Port::Number(8080)],
                loopback: vec![Port::Setting("port".into())],
                connect: vec!["127.0.0.1:5432".into()],
                hostnames: true,
            },
            http: vec!["api.example.org".into()],
            proc: vec!["git".into()],
            key: true,
            audiences: Vec::new(),
            topics: [
                (topic("verify:proof"), uses(&[Use::Read, Use::Watch])),
                (topic("verify:request"), uses(&[Use::Produce])),
            ]
            .into(),
            containers: [(topic("verify:proofs"), Mode::Read)].into(),
        };
        let component = Component {
            memory: 64 << 20,
            runs: [
                Place::Class(Class::Nixos),
                Place::Role(Role::Edge),
                Place::Command,
            ]
            .into(),
            settings: [("port".into(), "5000".into())].into(),
            grants,
            topics: [(
                topic("verify:request"),
                Retention::Period(30 * 24 * 60 * 60),
            )]
            .into(),
        };
        assert_eq!(COMPONENT.parse(), Ok(component));
    }

    #[test]
    fn a_place_that_is_no_class_role_or_kernel_of_the_command_is_refused() {
        let refused = "memory = \"1 MiB\"\nruns = [\"mac\"]".parse::<Component>();
        assert!(
            matches!(&refused, Err(Error::Value { key, .. }) if key.starts_with("runs")),
            "{refused:?}"
        );
    }

    #[test]
    fn a_key_the_file_does_not_know_is_refused_with_its_path() {
        let grant = "memory = \"1 MiB\"\n[grants]\ndisk = 1".parse::<Component>();
        match grant {
            Err(Error::Value { key, message, .. }) => assert!(
                key.starts_with("grants") && message.starts_with("unknown field `"),
                "{key}: {message}"
            ),
            other => panic!("{other:?}"),
        }
    }

    // A port of a `sockets` grant that names a setting is the port the setting holds; one whose
    // setting is unset, or holds no port, is refused.
    #[test]
    fn a_port_that_names_a_setting_is_the_port_it_holds() {
        let component: Component =
            "memory = \"1 MiB\"\n[grants]\nsockets = { listen = [443, \"http\"], loopback = [\"port\"] }"
                .parse()
                .expect("a component's file");
        let site = Name::from_static("site");
        let mut settings = BTreeMap::from([
            ("http".to_owned(), "8080".to_owned()),
            ("port".to_owned(), "5001".to_owned()),
        ]);
        let sockets = component.sockets(&site, &settings).expect("the sockets");
        assert_eq!(
            (&sockets.listen[..], &sockets.loopback[..]),
            (&[443, 8080][..], &[5001][..])
        );
        settings.insert("port".into(), "a port".into());
        assert!(matches!(
            component.sockets(&site, &settings),
            Err(Error::Port { .. })
        ));
        settings.remove("port");
        assert!(matches!(
            component.sockets(&site, &settings),
            Err(Error::Unset { .. })
        ));
        let beyond = "memory = \"1 MiB\"\n[grants]\nsockets = { listen = [70000] }";
        let refused = beyond.parse::<Component>();
        assert!(
            matches!(&refused, Err(Error::Value { key, .. }) if key.starts_with("grants.sockets.listen")),
            "{refused:?}"
        );
    }
}
