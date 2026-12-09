//! What `deploy` asks of nix and what nix answers: the commands that evaluate the configurations
//! of the locket's flake and an app's flake, and what each prints.
//!
//! The configurations are nix's standard outputs, `nixosConfigurations` and
//! `darwinConfigurations`, of the locket's flake (`nix/lib/outputs.nix`). Of each one asked for,
//! [`configurations`] has nix print its system's derivation, its platform and
//! `locket.requirements`, what its modules ask of locket. An app's flake is locked to the revision
//! its address names now ([`metadata`]), and the derivation of its component on a builder's
//! platform evaluated from the locked address ([`derivation`]).

use std::collections::BTreeMap;

use locket::schema::declaration::Platform;
use locket::schema::deploy::{Derivation, Forward, Host, Network, Secrets};
use locket::schema::provider::dns::{Kind, Record};
use locket::schema::provider::machine::Ports;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::Error;

/// The directory of the store, which the component's grant reads.
pub const STORE: &str = "/nix/store";

/// The outputs of a locket's flake that hold its hosts' configurations.
pub const OUTPUTS: [&str; 2] = ["nixosConfigurations", "darwinConfigurations"];

/// The arguments of nix's feature flags, before each command's own.
const FLAKES: [&str; 2] = ["--extra-experimental-features", "flakes"];

/// Returns the arguments of `nix` that print, of each configuration of the output `output` of the
/// flake in `directory` named in `names`, its system's derivation, its platform and its
/// `locket.requirements`, as JSON by name.
pub fn configurations(directory: &str, output: &str, names: &[String]) -> Vec<String> {
    let json = serde_json::to_string(names).expect("names encode as JSON");
    let apply = format!(
        "configurations: builtins.mapAttrs (name: configuration: {{ \
         system = configuration.config.system.build.toplevel.drvPath; \
         platform = configuration.config.nixpkgs.hostPlatform.system; \
         requirements = configuration.config.locket.requirements; \
         }}) (builtins.intersectAttrs (builtins.listToAttrs (map (name: {{ inherit name; value = null; }}) \
         (builtins.fromJSON {}))) configurations)",
        string(&json)
    );
    let flake = format!("{directory}#{output}");
    FLAKES
        .into_iter()
        .chain(["eval", "--json", flake.as_str(), "--apply", apply.as_str()])
        .map(str::to_owned)
        .collect()
}

/// Returns the arguments of `nix` that print the metadata of the flake at `address`, locked to
/// the revision it names now, as JSON.
pub fn metadata(address: &str) -> Vec<String> {
    FLAKES
        .into_iter()
        .chain(["flake", "metadata", "--json", address])
        .map(str::to_owned)
        .collect()
}

/// Returns the arguments of `nix` that place the source of the flake at `locked` in the store
/// and print where, as JSON.
pub fn prefetch(locked: &str) -> Vec<String> {
    FLAKES
        .into_iter()
        .chain(["flake", "prefetch", "--json", locked])
        .map(str::to_owned)
        .collect()
}

/// Returns the arguments of `nix` that print the store path of the derivation of the component
/// the flake at `locked` builds on `platform`: its package `default`.
pub fn derivation(locked: &str, platform: Platform) -> Vec<String> {
    let installable = format!("{locked}#packages.{}.default.drvPath", platform.as_str());
    FLAKES
        .into_iter()
        .chain(["eval", "--raw", installable.as_str()])
        .map(str::to_owned)
        .collect()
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

/// A configuration, as [`configurations`] prints it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Printed {
    system: String,
    platform: String,
    requirements: Required,
}

/// `locket.requirements` of a configuration (`nix/modules/locket.nix`, `secrets.nix`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Required {
    network: BTreeMap<String, Named>,
    firewall: Firewall,
    secrets: Read,
}

/// A name of `locket.network`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    ports: BTreeMap<String, u16>,
    records: Vec<Stated>,
}

/// A record of a name.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    #[serde(rename = "type")]
    kind: String,
    value: String,
}

/// The ports a configuration's vendor's firewall admits.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Firewall {
    tcp: Vec<u16>,
    udp: Vec<u16>,
}

/// The sealed files a configuration reads.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    services: Vec<String>,
    users: BTreeMap<String, Vec<String>>,
}

/// Returns the hosts [`configurations`] printed in `json`, by name.
///
/// # Errors
///
/// Returns [`Error::Invalid`] where nix printed what does not parse.
pub fn hosts(json: &[u8]) -> Result<BTreeMap<String, Host>, Error> {
    let printed: BTreeMap<String, Printed> = parse("evaluation of the configurations", json)?;
    printed
        .into_iter()
        .map(|(name, printed)| Ok((name, printed.host()?)))
        .collect()
}

impl Printed {
    /// Returns the host as `deploy` answers it.
    fn host(self) -> Result<Host, Error> {
        let invalid = |what: &'static str, value: &str| Error::Invalid {
            what,
            value: value.to_owned(),
        };
        let platform: Platform = self
            .platform
            .parse()
            .map_err(|_| invalid("platform", &self.platform))?;
        let mut network = Vec::new();
        for (name, named) in self.requirements.network {
            let mut ports = Vec::new();
            for (port, to) in named.ports {
                let port = port.parse().map_err(|_| invalid("port", &port))?;
                ports.push(Forward { port, to });
            }
            let mut records = Vec::new();
            for stated in named.records {
                let kind: Kind = stated
                    .kind
                    .parse()
                    .map_err(|_| invalid("record type", &stated.kind))?;
                records.push(Record {
                    name: name.clone(),
                    kind,
                    value: stated.value,
                });
            }
            network.push(Network {
                name,
                ports,
                records,
            });
        }
        let read = self.requirements.secrets;
        Ok(Host {
            system: Derivation {
                path: self.system,
                platform: platform.into(),
            },
            network,
            firewall: Ports {
                tcp: self.requirements.firewall.tcp,
                udp: self.requirements.firewall.udp,
            },
            secrets: Secrets {
                services: read.services,
                users: read.users.into_iter().collect(),
            },
        })
    }
}

/// The metadata of a flake, as [`metadata`] prints it: what `deploy` reads of it.
#[derive(Debug, Deserialize)]
pub struct Metadata {
    /// The flake's address, locked to the revision evaluated.
    pub url: String,
}

/// A flake's source in the store, as [`prefetch`] prints it: what `deploy` reads of it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    /// The store path of the source.
    pub store_path: String,
}

/// Returns the metadata [`metadata`] printed in `json`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] where nix printed what does not parse.
pub fn locked(json: &[u8]) -> Result<Metadata, Error> {
    parse("flake metadata", json)
}

/// Returns the source [`prefetch`] printed in `json`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] where nix printed what does not parse.
pub fn source(json: &[u8]) -> Result<Source, Error> {
    parse("flake source", json)
}

/// Returns `path` relative to [`STORE`]: a path under it, each of its names neither empty, `.`
/// nor `..`.
///
/// # Errors
///
/// Returns [`Error::Outside`] for a path that is not under the store.
pub fn relative(path: &str) -> Result<&str, Error> {
    let outside = || Error::Outside(path.to_owned());
    let relative = path
        .strip_prefix(STORE)
        .and_then(|path| path.strip_prefix('/'))
        .ok_or_else(outside)?;
    let named = |name: &str| !matches!(name, "" | "." | "..");
    if relative.split('/').all(named) {
        Ok(relative)
    } else {
        Err(outside())
    }
}

/// Returns the value `json` holds, which is `what`.
fn parse<T: DeserializeOwned>(what: &'static str, json: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(json).map_err(|_| Error::Invalid {
        what,
        value: String::from_utf8_lossy(json).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use expect_test::expect;
    use locket::schema::provider::machine::Platform as Carried;

    use super::*;

    #[test]
    fn the_command_applies_a_function_to_the_configurations_named_as_a_nix_string() {
        let command = configurations("/locket", OUTPUTS[0], &["one/exeter".into()]);
        expect![[r#"
            [
                "--extra-experimental-features",
                "flakes",
                "eval",
                "--json",
                "/locket#nixosConfigurations",
                "--apply",
                "configurations: builtins.mapAttrs (name: configuration: { system = configuration.config.system.build.toplevel.drvPath; platform = configuration.config.nixpkgs.hostPlatform.system; requirements = configuration.config.locket.requirements; }) (builtins.intersectAttrs (builtins.listToAttrs (map (name: { inherit name; value = null; }) (builtins.fromJSON \"[\\\"one/exeter\\\"]\"))) configurations)",
            ]
        "#]]
        .assert_debug_eq(&command);
    }

    #[test]
    fn what_nix_prints_of_a_configuration_is_its_system_names_firewall_and_sealed_files() {
        let json = serde_json::json!({
            "exeter": {
                "system": "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-nixos-system-exeter.drv",
                "platform": "x86_64-linux",
                "requirements": {
                    "network": {
                        "mail.example.org": {
                            "ports": { "25": 10025 },
                            "records": [{ "type": "MX", "value": "10 mail.example.org" }],
                        },
                    },
                    "firewall": { "tcp": [25, 80, 443], "udp": [23566] },
                    "secrets": { "services": ["resend-key"], "users": { "dyl": ["git-token"] } },
                },
            },
            "laptop": {
                "system": "/nix/store/1c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-darwin-system.drv",
                "platform": "aarch64-darwin",
                "requirements": {
                    "network": {},
                    "firewall": { "tcp": [], "udp": [] },
                    "secrets": { "services": [], "users": {} },
                },
            },
        });
        let hosts = hosts(&serde_json::to_vec(&json).expect("JSON")).expect("the hosts");
        let exeter = &hosts["exeter"];
        assert_eq!(exeter.system.platform, Carried::X8664Linux);
        assert_eq!(
            exeter.network,
            [Network {
                name: "mail.example.org".into(),
                ports: vec![Forward {
                    port: 25,
                    to: 10025
                }],
                records: vec![Record {
                    name: "mail.example.org".into(),
                    kind: Kind::Mx,
                    value: "10 mail.example.org".into(),
                }],
            }]
        );
        assert_eq!(exeter.firewall.udp, [23566]);
        assert_eq!(exeter.secrets.services, ["resend-key"]);
        assert_eq!(
            exeter.secrets.users,
            [("dyl".to_owned(), vec!["git-token".to_owned()])]
        );
        let laptop = &hosts["laptop"];
        assert!(laptop.secrets.services.is_empty() && laptop.secrets.users.is_empty());
        let unknown = serde_json::json!({ "a": { "system": "/nix/store/a.drv", "platform": "mips", "requirements": { "network": {}, "firewall": { "tcp": [], "udp": [] }, "secrets": { "services": [], "users": {} } } } });
        assert!(matches!(
            super::hosts(&serde_json::to_vec(&unknown).expect("JSON")),
            Err(Error::Invalid { .. })
        ));
    }

    #[test]
    fn an_app_is_locked_then_evaluated_on_its_platform_and_its_source_placed() {
        let metadata = br#"{ "url": "github:o/site/0c7ydlc", "revision": "0c7ydlc" }"#;
        let locked = locked(metadata).expect("the metadata");
        assert_eq!(locked.url, "github:o/site/0c7ydlc");
        let command = derivation(&locked.url, Platform::Aarch64Linux);
        assert_eq!(
            command.last().map(String::as_str),
            Some("github:o/site/0c7ydlc#packages.aarch64-linux.default.drvPath")
        );
        let prefetched = br#"{ "hash": "sha256-0c7", "storePath": "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-source" }"#;
        assert_eq!(
            source(prefetched).expect("the source").store_path,
            "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-source"
        );
        assert_eq!(
            prefetch(&locked.url).last().map(String::as_str),
            Some("github:o/site/0c7ydlc")
        );
    }

    #[test]
    fn a_directory_is_read_relative_to_the_store_and_one_outside_it_is_refused() {
        assert_eq!(
            relative("/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-source").ok(),
            Some("0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-source")
        );
        for outside in [
            "/etc",
            "/nix/store",
            "/nix/storage/a",
            "/nix/store/a/../../../etc",
            "/nix/store//etc",
            "nix/store/a",
        ] {
            assert!(
                matches!(relative(outside), Err(Error::Outside(_))),
                "{outside}"
            );
        }
    }
}
