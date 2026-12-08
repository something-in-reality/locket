//! What `deploy` asks of nix and what nix answers: the arguments of the output `locket` of the
//! locket's flake (`nix/lib/evaluate.nix`), the command that applies it, and its result.

use std::collections::BTreeMap;

use identity::Name;
use locket::bucket::Bucket;
use locket::declaration::{Hosts, Platform};
use locket::deploy::Requirements;
use locket::dns::{Kind, Record};
use locket::machine::Ports;
use manifest::Manifest;
use serde::{Deserialize, Serialize};

/// The component that builds derivations: a component with a source is built on the platform of
/// its first host.
pub(crate) const BUILDER: &str = "nix";

/// The arguments of the output `locket`.
#[derive(Debug, Serialize)]
pub(crate) struct Arguments<'a> {
    hosts: BTreeMap<&'a str, HostArguments<'a>>,
    components: BTreeMap<&'a str, ComponentArguments<'a>>,
}

/// A host locket switches: its platform, its modules, and the TCP ports its components listen on.
#[derive(Debug, Serialize)]
struct HostArguments<'a> {
    platform: &'static str,
    modules: &'a [String],
    listen: Vec<u16>,
}

/// A component with a source: the input that builds it, and the platform it is built on.
#[derive(Debug, Serialize)]
struct ComponentArguments<'a> {
    source: &'a str,
    platform: &'static str,
}

impl<'a> Arguments<'a> {
    /// Returns the arguments that evaluate `manifest`: each host with modules, and each component
    /// with a source.
    ///
    /// # Errors
    ///
    /// Returns why a component with a source has no platform to be built on: no host runs
    /// [`BUILDER`].
    pub(crate) fn of(manifest: &'a Manifest) -> Result<Arguments<'a>, String> {
        let hosts = manifest
            .hosts
            .iter()
            .filter_map(|(name, host)| {
                let modules = host.modules.as_deref()?;
                let listen = listening(manifest, name);
                Some((
                    name.as_str(),
                    HostArguments {
                        platform: host.platform.as_str(),
                        modules,
                        listen,
                    },
                ))
            })
            .collect();
        let mut components = BTreeMap::new();
        for (name, component) in &manifest.components {
            let Some(source) = component.source.as_deref() else {
                continue;
            };
            let platform = builder(manifest).ok_or_else(|| {
                format!("`{name}` is built from a source, and no host runs `{BUILDER}`")
            })?;
            components.insert(
                name.as_str(),
                ComponentArguments {
                    source,
                    platform: platform.as_str(),
                },
            );
        }
        Ok(Arguments { hosts, components })
    }

    /// Returns the arguments of `nix` that apply the output `locket` of the flake at `directory`
    /// to these arguments, and print the result as JSON.
    pub(crate) fn command(&self, directory: &str) -> Vec<String> {
        let json = serde_json::to_string(self).expect("arguments encode as JSON");
        let apply = format!("locket: locket (builtins.fromJSON {})", string(&json));
        let flake = format!("{directory}#locket");
        [
            "--extra-experimental-features",
            "nix-command flakes",
            "eval",
            "--json",
            flake.as_str(),
            "--apply",
            apply.as_str(),
        ]
        .map(String::from)
        .into()
    }
}

/// Returns the TCP ports the components on `host` are granted to listen on, in order, once each.
pub(crate) fn listening(manifest: &Manifest, host: &Name) -> Vec<u16> {
    let mut ports: Vec<u16> = manifest
        .components
        .values()
        .filter(|component| match &component.hosts {
            Hosts::Named(hosts) => hosts.iter().any(|named| named == host.as_str()),
            Hosts::Operator => false,
        })
        .flat_map(|component| component.grants.sockets.listen.iter().copied())
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Returns the platform components are built on: that of the first host of [`BUILDER`].
pub(crate) fn builder(manifest: &Manifest) -> Option<Platform> {
    let builder = manifest.components.get(BUILDER)?;
    let Hosts::Named(hosts) = &builder.hosts else {
        return None;
    };
    let host = manifest.hosts.get(hosts.first()?.as_str())?;
    Some(host.platform)
}

/// Returns `text` as a nix string literal.
fn string(text: &str) -> String {
    let mut literal = String::with_capacity(text.len() + 2);
    literal.push('"');
    for character in text.chars() {
        match character {
            '"' | '\\' | '$' => {
                literal.push('\\');
                literal.push(character);
            }
            '\n' => literal.push_str("\\n"),
            _ => literal.push(character),
        }
    }
    literal.push('"');
    literal
}

/// What the output `locket` evaluates to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Evaluation {
    /// Each host locket switches, by name.
    pub(crate) hosts: BTreeMap<String, Host>,
    /// Each component with a source, by name.
    pub(crate) components: BTreeMap<String, Component>,
}

/// A host's system and requirements.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Host {
    /// The store path of its toplevel's derivation.
    pub(crate) system: String,
    /// What its modules require of the accounts.
    pub(crate) requirements: Required,
}

/// A component's derivation and world.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Component {
    /// The store path of its derivation.
    pub(crate) derivation: String,
    /// The text of its `world.wit`.
    pub(crate) world: String,
}

/// `locket.requirements` of a host's system (`nix/lib/requires.nix`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Required {
    names: Vec<String>,
    records: Vec<RequiredRecord>,
    buckets: BTreeMap<String, RequiredBucket>,
    tcp: Vec<u16>,
    udp: Vec<u16>,
}

/// A record a host's modules state.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequiredRecord {
    name: String,
    #[serde(rename = "type")]
    kind: RequiredKind,
    value: String,
}

/// A record's type as a module states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum RequiredKind {
    A,
    Aaaa,
    Caa,
    Cname,
    Mx,
    Ns,
    Srv,
    Tlsa,
    Txt,
}

/// A bucket a host's modules state.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequiredBucket {
    provider: String,
    settings: BTreeMap<String, String>,
}

impl Required {
    /// Returns what the host requires of the accounts beside its machine.
    pub(crate) fn requirements(&self) -> Requirements {
        let records = self
            .records
            .iter()
            .map(|record| Record {
                name: record.name.clone(),
                kind: record.kind.into(),
                value: record.value.clone(),
            })
            .collect();
        let mut buckets: BTreeMap<String, Vec<Bucket>> = BTreeMap::new();
        for (name, bucket) in &self.buckets {
            let stated = Bucket {
                name: name.clone(),
                settings: bucket.settings.clone(),
            };
            buckets
                .entry(bucket.provider.clone())
                .or_default()
                .push(stated);
        }
        Requirements {
            names: self.names.clone(),
            records,
            buckets,
        }
    }

    /// Returns the ports the host's firewall admits from anywhere.
    pub(crate) fn ports(&self) -> Ports {
        Ports {
            tcp: self.tcp.clone(),
            udp: self.udp.clone(),
        }
    }
}

impl From<RequiredKind> for Kind {
    fn from(kind: RequiredKind) -> Kind {
        match kind {
            RequiredKind::A => Kind::A,
            RequiredKind::Aaaa => Kind::Aaaa,
            RequiredKind::Caa => Kind::Caa,
            RequiredKind::Cname => Kind::Cname,
            RequiredKind::Mx => Kind::Mx,
            RequiredKind::Ns => Kind::Ns,
            RequiredKind::Srv => Kind::Srv,
            RequiredKind::Tlsa => Kind::Tlsa,
            RequiredKind::Txt => Kind::Txt,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"
        name = "home"
        [hosts.exeter]
        platform = "aarch64-linux"
        modules = ["base"]
        [hosts.laptop]
        platform = "aarch64-darwin"
        [components.nix]
        hosts = ["exeter"]
        [components.reverse-proxy]
        hosts = ["exeter"]
        grants = { sockets = { listen = [443, 80] } }
        [components.site]
        source = "site"
        hosts = ["exeter", "laptop"]
        grants = { sockets = { listen = [80] } }
    "#;

    #[test]
    fn arguments_name_switched_hosts_and_built_components() {
        let manifest = Manifest::parse(MANIFEST).expect("a manifest");
        let arguments = Arguments::of(&manifest).expect("arguments");
        let json = serde_json::to_value(&arguments).expect("JSON");
        assert_eq!(
            json,
            serde_json::json!({
                "hosts": { "exeter": { "platform": "aarch64-linux", "modules": ["base"], "listen": [80, 443] } },
                "components": { "site": { "source": "site", "platform": "aarch64-linux" } },
            })
        );
    }

    #[test]
    fn source_with_no_builder_is_refused() {
        let text = MANIFEST.replace("[components.nix]\n        hosts = [\"exeter\"]", "");
        let manifest = Manifest::parse(&text).expect("a manifest");
        let refused = Arguments::of(&manifest).expect_err("no builder");
        assert_eq!(
            refused,
            "`site` is built from a source, and no host runs `nix`"
        );
    }

    #[test]
    fn command_applies_the_output_to_a_nix_string() {
        let manifest = Manifest::parse(MANIFEST).expect("a manifest");
        let command = Arguments::of(&manifest)
            .expect("arguments")
            .command("/locket");
        assert_eq!(command[3..6], ["eval", "--json", "/locket#locket"]);
        let apply = &command[7];
        assert!(
            apply.starts_with("locket: locket (builtins.fromJSON \"{\\\"hosts\\\":"),
            "{apply}"
        );
        assert_eq!(string("a\"b\\c${d}\n"), "\"a\\\"b\\\\c\\${d}\\n\"");
    }

    #[test]
    fn evaluation_reads_requirements_by_provider() {
        let evaluation: Evaluation = serde_json::from_value(serde_json::json!({
            "hosts": { "exeter": {
                "system": "/nix/store/a-nixos-system-exeter.drv",
                "requirements": {
                    "names": ["mail.example.org"],
                    "records": [{ "name": "example.org", "type": "MX", "value": "10 mail.example.org" }],
                    "buckets": { "backup": { "provider": "google-cloud", "settings": { "class": "cold" } } },
                    "tcp": [25, 443],
                    "udp": [],
                },
            } },
            "components": { "site": { "derivation": "/nix/store/b-site.drv", "world": "world site {}" } },
        }))
        .expect("an evaluation");
        let required = &evaluation.hosts["exeter"].requirements;
        let requirements = required.requirements();
        assert_eq!(requirements.names, ["mail.example.org"]);
        assert_eq!(requirements.records[0].kind, Kind::Mx);
        let bucket = Bucket {
            name: "backup".into(),
            settings: [("class".into(), "cold".into())].into(),
        };
        assert_eq!(requirements.buckets["google-cloud"], [bucket]);
        assert_eq!(
            required.ports(),
            Ports {
                tcp: vec![25, 443],
                udp: vec![]
            }
        );
    }
}
