//! A component's `component.toml`: its requirements and, for a component of locket's release,
//! where it runs and its settings.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use bytesize::ByteSize;
use schema::declaration::{Grants, Platform, Sockets, World};
use schema::{Name, Retention, TopicName};
use serde::Deserialize;
use serde::de::{self, Deserializer, IntoDeserializer as _};
use serde_with::{DeserializeFromStr, DisplayFromStr, serde_as};

use crate::{Error, Role, parse};

/// A component's `component.toml`.
///
/// ```toml
/// memory = "64 MiB"
/// runs = ["nixos", "darwin", "command"]   # only for a component of locket's release
///
/// [settings]                              # values, each a string
/// port = "5000"
///
/// [grants]
/// filesystem = { "/var/lib/site" = "read", "uploads" = "write" }
/// state = true
/// sockets = { listen = [8080], loopback = ["port"], connect = ["127.0.0.1:5432"] }
/// http = ["api.example.org"]             # over https, on 443 or the port given as `host:port`
/// proc = ["git"]
/// keys = ["account-key"]                 # kept in memory, for a library that signs no other way
/// topics = { "verify:proof" = "read", "verify:request" = "write" }
/// containers = { "verify:proofs" = "read" }
///
/// [topics."verify:request"]               # a topic this component writes
/// retention = "30 days"                   # a period, or `forever`; or `compact = true`
/// ```
///
/// A `filesystem` grant names a path, or a setting whose value is the directory. A port in the
/// `listen` and `loopback` lists of `sockets` is a number, or the name of a setting whose value
/// is a port ([`Port`]).
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    /// The maximum memory of an instance, in bytes, written as a size such as `64 MiB`.
    #[serde(deserialize_with = "memory")]
    pub memory: u64,
    /// Where a component of locket's release runs. Empty for an app, which the locket's file
    /// places.
    #[serde(default)]
    pub runs: BTreeSet<Place>,
    /// The component's settings, each with its value.
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    /// The resources its imports can reach, as written in the file. [`Component::grants`]
    /// resolves the settings these name.
    #[serde(default)]
    pub grants: Grants<Port>,
    /// Each topic the component produces, with the topic's retention.
    #[serde(default, deserialize_with = "topics")]
    pub topics: BTreeMap<TopicName, Retention>,
}

/// Where a component of locket's release runs: on each host of a class or a role, on each host
/// whose modules serve a hostname, or in the operator's kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr)]
pub enum Place {
    /// Each host of the class.
    Class(Class),
    /// Each host with the role.
    Role(Role),
    /// The operator's kernel.
    Command,
    /// The operator's kernel, if `accounts/<component>/` contains an account.
    Account,
    /// Each host whose modules serve a hostname on a port, through `locket.hostnames`.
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
                .or_else(|_| {
                    let role = Role::deserialize(text.into_deserializer());
                    role.map(Place::Role).map_err(|_: de::value::Error| ())
                })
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

/// The class of a host's system, determined by its platform: NixOS or nix-darwin.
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

/// A port of a `sockets` grant as written in `component.toml`: a number, or the name of a
/// setting whose value is a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Port {
    /// The port.
    Number(u16),
    /// The setting whose value is the port.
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

/// The settings that a component's source declares: its world, from its `world.wit`, and its
/// `component.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    /// The component's world.
    pub world: World,
    /// The component's `component.toml`.
    pub component: Component,
}

impl Component {
    /// The name of the file next to a component's `world.wit`.
    pub const FILE: &'static str = "component.toml";

    /// The memory of an app whose flake has no `component.toml`.
    pub const MEMORY: u64 = 64 << 20;

    /// Returns the requirements of an app whose flake has no `component.toml`:
    /// [`Component::MEMORY`], and no grants, settings or topics.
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

    /// Returns the grants of the component `component`, whose settings are `settings`. Each
    /// `filesystem` grant that names a setting instead of a path grants the directory in the
    /// setting's value, and each port of [`sockets`](Component::sockets) is resolved to a number.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unset`] if a grant names a setting missing from `settings`, and
    /// [`Error::Port`] if a port's setting does not contain a port.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::collections::BTreeMap;
    ///
    /// use schema::Name;
    /// use manifest::Component;
    ///
    /// let component: Component =
    ///     "memory = \"1 MiB\"\n[grants]\nfilesystem = { \"guests\" = \"write\" }\n".parse()?;
    /// let settings = BTreeMap::from([("guests".to_owned(), "/var/lib/guests".to_owned())]);
    /// let grants = component.grants(&Name::from_static("hypervisor"), &settings)?;
    /// assert!(grants.filesystem.contains_key("/var/lib/guests"));
    /// # Ok::<(), manifest::Error>(())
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
            keys: grants.keys.clone(),
            audiences: grants.audiences.clone(),
            topics: grants.topics.clone(),
            containers: grants.containers.clone(),
        })
    }

    /// Returns the sockets granted to the component `component`, whose settings are `settings`.
    /// Each port is the number written in the grant, or the value of the setting it names.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Unset`] if a port names a setting missing from `settings`, and
    /// [`Error::Port`] if that setting does not contain a port.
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
    /// key that is unknown or whose value the grammar rejects.
    ///
    /// # Examples
    ///
    /// ```
    /// use manifest::Component;
    ///
    /// let component: Component = "memory = \"64 MiB\"\n[grants]\nproc = [\"git\"]\n".parse()?;
    /// assert_eq!(component.memory, 64 << 20);
    /// # Ok::<(), manifest::Error>(())
    /// ```
    fn from_str(text: &str) -> Result<Component, Error> {
        parse(text, Component::FILE)
    }
}

/// Returns the value of the setting `name`, named by a grant of the component `component`, whose
/// settings are `settings`.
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

/// Reads a component's `memory`, a size, as a number of bytes.
fn memory<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let text = String::deserialize(deserializer)?;
    let size = text
        .parse::<ByteSize>()
        .map_err(|_| de::Error::custom(format!("expected a size, as `64 MiB`, found `{text}`")))?;
    Ok(size.as_u64())
}

/// Reads a component's `topics`: each topic it produces, with its retention. A topic sets exactly
/// one of `retention`, a period or `forever`, and `compact = true`.
fn topics<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<TopicName, Retention>, D::Error> {
    /// A topic as written in the file.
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
    use std::assert_matches;
    use std::collections::{BTreeMap, BTreeSet};

    use schema::declaration::{Grants, Mode, Sockets};
    use schema::{Retention, TopicName};

    use crate::fixture::*;
    use crate::*;

    #[test]
    fn component_toml_states_memory_grants_and_retention() {
        let text = "memory = \"64 MiB\"\n[grants]\nproc = [\"git\"]\n\
                    [topics.\"site:request\"]\nretention = \"30 days\"\n\
                    [topics.\"site:state\"]\ncompact = true\n";
        let stated = Component {
            memory: 64 << 20,
            runs: BTreeSet::new(),
            settings: BTreeMap::new(),
            grants: Grants {
                proc: vec!["git".to_owned()],
                ..Grants::default()
            },
            topics: BTreeMap::from([
                (
                    TopicName::from_static("site:request"),
                    Retention::Period(2_592_000),
                ),
                (TopicName::from_static("site:state"), Retention::Compact),
            ]),
        };
        assert_eq!(text.parse(), Ok(stated));
        let both = "memory = \"64 MiB\"\n[topics.\"site:state\"]\n\
                    retention = \"forever\"\ncompact = true\n";
        assert_matches!(both.parse::<Component>(), Err(Error::Value { .. }));
    }

    #[test]
    fn an_http_grant_parses_to_authorities() {
        let text = "memory = \"1 MiB\"\n[grants]\n\
                    http = [\"api.example.org\", \"registry.example.org:8443\"]\n";
        let component: Component = text.parse().expect("a `component.toml`");
        let authority = |text: &str| text.parse().expect("an authority");
        let granted = Grants {
            http: vec![
                authority("api.example.org"),
                authority("registry.example.org:8443"),
            ],
            ..Grants::default()
        };
        assert_eq!(component.grants(&HYPERVISOR, &BTreeMap::new()), Ok(granted));
        let refused = "memory = \"1 MiB\"\n[grants]\nhttp = [\"https://api.example.org/\"]\n";
        assert_matches!(refused.parse::<Component>(), Err(Error::Value { .. }));
    }

    #[test]
    fn a_grant_naming_a_setting_takes_its_value() {
        let text = "memory = \"1 MiB\"\n[grants]\nfilesystem = { guests = \"write\" }\n\
                    sockets = { listen = [\"port\"] }\n";
        let component: Component = text.parse().expect("a `component.toml`");
        let settings = |port: &str| {
            let guests = ("guests".to_owned(), "/var/lib/guests".to_owned());
            BTreeMap::from([guests, ("port".to_owned(), port.to_owned())])
        };
        let granted = Grants {
            filesystem: BTreeMap::from([("/var/lib/guests".to_owned(), Mode::Write)]),
            sockets: Sockets {
                listen: vec![8080],
                ..Sockets::default()
            },
            ..Grants::default()
        };
        assert_eq!(
            component.grants(&HYPERVISOR, &settings("8080")),
            Ok(granted)
        );
        let unset = Error::Unset {
            component: HYPERVISOR,
            setting: "guests".to_owned(),
        };
        assert_eq!(component.grants(&HYPERVISOR, &BTreeMap::new()), Err(unset));
        let port = Error::Port {
            component: HYPERVISOR,
            setting: "port".to_owned(),
            value: "eighty".to_owned(),
        };
        assert_eq!(
            component.grants(&HYPERVISOR, &settings("eighty")),
            Err(port)
        );
    }
}
