//! What `deploy` asks of nix and what nix answers: the arguments of the two functions of the
//! output `locket` of the locket's flake (`nix/lib/evaluate.nix`), the command that applies
//! each, and what each returns.
//!
//! [`COMPONENTS`] names each WebAssembly component's directory in the store, which holds its
//! `world.wit`, its `deps/` and its `component.toml`. A component's grants state the ports it
//! listens on and whether it builds, so [`DERIVATIONS`] is applied after: it evaluates each
//! host's system, its firewall admitting the ports its components listen on, and the derivation
//! of each component a flake's input provides, on the platform of a builder. A component of the
//! release has no derivation: the `locket` command is installed with it.

use std::collections::{BTreeMap, BTreeSet};

use locket::schema::declaration::{Platform, Use, World};
use locket::schema::deploy::{Component, Evaluated, Host, Note, Requirements, SecretFile};
use locket::schema::nix::{Derivation, StorePath};
use locket::schema::provider::{Bucket, Kind, Ports, Record};
use locket::schema::{Event as _, Name};
use manifest::Manifest;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize, Serializer};

use crate::Error;
use crate::secrets::{self, Opened};

/// The directory of the store, which the component's grant reads.
pub const STORE: &str = "/nix/store";

/// The output of the locket's flake whose functions the evaluation applies.
const OUTPUT: &str = "locket";

/// The function that returns each component's directory.
pub const COMPONENTS: &str = "components";

/// The function that returns each host's system and each component's derivation.
pub const DERIVATIONS: &str = "derivations";

/// What the files of a WebAssembly component's directory state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stated {
    /// Its world, as its `world.wit` and `deps/` resolve.
    pub world: World,
    /// Its `component.toml`, parsed.
    pub requirements: manifest::Requirements,
    /// The text of its `component.toml`.
    pub text: String,
}

/// A component's arguments of [`COMPONENTS`]: the input of the locket's flake that provides it;
/// `None` for a component of locket's release, which locket's own flake provides.
#[derive(Debug, Serialize)]
pub struct Source<'a> {
    source: Option<&'a str>,
}

/// The arguments of [`DERIVATIONS`].
#[derive(Debug, Serialize)]
pub struct Arguments<'a> {
    hosts: BTreeMap<&'a Name, HostArguments<'a>>,
    components: BTreeMap<&'a Name, ComponentArguments<'a>>,
}

/// A host locket switches: its platform, its modules, and the TCP ports its components' grants
/// listen on.
#[derive(Debug, Serialize)]
struct HostArguments<'a> {
    #[serde(serialize_with = "platform")]
    platform: Platform,
    modules: &'a [String],
    listen: Vec<u16>,
}

/// A component a flake's input provides: the input, and the platform it is built on.
#[derive(Debug, Serialize)]
struct ComponentArguments<'a> {
    source: &'a str,
    #[serde(serialize_with = "platform")]
    platform: Platform,
}

/// Writes a platform by its name in nix.
fn platform<S: Serializer>(platform: &Platform, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(platform.as_str())
}

/// Returns the arguments of `nix` that apply the function `function` of the output `locket` of
/// the flake in `directory` to `arguments`, and print what it returns as JSON.
pub fn command(directory: &str, function: &str, arguments: &impl Serialize) -> Vec<String> {
    let json = serde_json::to_string(arguments).expect("arguments encode as JSON");
    let apply = format!(
        "{OUTPUT}: {OUTPUT}.{function} (builtins.fromJSON {})",
        string(&json)
    );
    let flake = format!("{directory}#{OUTPUT}");
    let arguments = [
        "--extra-experimental-features",
        "flakes",
        "eval",
        "--json",
        flake.as_str(),
    ];
    arguments
        .into_iter()
        .chain(["--apply", apply.as_str()])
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

/// Returns the arguments of [`COMPONENTS`]: each WebAssembly component `manifest` places, by the
/// input that provides it.
pub fn sources(manifest: &Manifest) -> BTreeMap<&str, Source<'_>> {
    let sourced = manifest.components.iter();
    sourced
        .map(|(name, component)| {
            (
                name.as_str(),
                Source {
                    source: component.source.as_deref(),
                },
            )
        })
        .collect()
}

/// Returns what [`COMPONENTS`] printed: each component's directory, by the component, as a path
/// relative to [`STORE`].
///
/// # Errors
///
/// Returns [`Error::Invalid`] where nix printed what does not parse, and [`Error::Outside`] for a
/// directory that is not of the store.
pub fn directories(json: &[u8]) -> Result<BTreeMap<Name, String>, Error> {
    let printed: BTreeMap<Name, String> = parse("evaluation of the components", json)?;
    printed
        .into_iter()
        .map(|(component, directory)| Ok((component, relative(&directory)?.to_owned())))
        .collect()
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

/// Returns the arguments of [`DERIVATIONS`]: each host with modules, with its platform, its
/// modules and the ports its components listen on; and each WebAssembly component a flake's input
/// provides, built on the first platform, in [`Platform`]'s order, a builder runs on.
///
/// A builder is a component `stated` grants to watch `locket:derivation@1`, on its hosts. A port
/// a component listens on that names a setting is the port its setting in `manifest` holds.
///
/// # Errors
///
/// Returns [`Error::Invalid`] for a component `stated` lacks, [`Error::Requirements`] for a port
/// whose setting holds none, and [`Error::NoBuilder`] for a host whose platform no builder runs
/// on, or a component where no builder runs.
pub fn derivations<'a>(
    manifest: &'a Manifest,
    stated: &BTreeMap<Name, Stated>,
) -> Result<Arguments<'a>, Error> {
    let of = |name: &str| {
        stated.get(name).ok_or_else(|| Error::Invalid {
            what: "evaluation of the components",
            value: format!("no directory of `{name}`"),
        })
    };
    let mut builders = BTreeSet::new();
    let mut listen: BTreeMap<&str, BTreeSet<u16>> = BTreeMap::new();
    for (name, component) in &manifest.components {
        let requirements = &of(name)?.requirements;
        let watched = requirements
            .grants
            .topics
            .get(&Derivation::TOPIC)
            .is_some_and(|uses| uses.contains(&Use::Watch));
        let sockets = requirements
            .sockets(name, &component.settings)
            .map_err(|source| Error::Requirements {
                component: name.to_string(),
                source,
            })?;
        for host in &component.hosts {
            listen
                .entry(host.as_str())
                .or_default()
                .extend(&sockets.listen);
            if watched && let Some(host) = manifest.hosts.get(host) {
                builders.insert(host.platform);
            }
        }
    }
    let mut hosts = BTreeMap::new();
    for (name, host) in &manifest.hosts {
        let Some(modules) = &host.modules else {
            continue;
        };
        if !builders.contains(&host.platform) {
            return Err(Error::NoBuilder(name.clone()));
        }
        let ports = listen
            .get(name.as_str())
            .map(|ports| ports.iter().copied().collect());
        let arguments = HostArguments {
            platform: host.platform,
            modules,
            listen: ports.unwrap_or_default(),
        };
        hosts.insert(name, arguments);
    }
    let mut components = BTreeMap::new();
    for (name, component) in &manifest.components {
        let Some(source) = component.source.as_deref() else {
            continue;
        };
        let platform = *builders
            .first()
            .ok_or_else(|| Error::NoBuilder(name.clone()))?;
        components.insert(name, ComponentArguments { source, platform });
    }
    Ok(Arguments { hosts, components })
}

/// What [`DERIVATIONS`] prints.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Printed {
    /// Each host's system and requirements.
    hosts: BTreeMap<Name, PrintedHost>,
    /// Each component's derivation.
    components: BTreeMap<Name, String>,
}

/// A host's system and requirements, as [`DERIVATIONS`] prints them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrintedHost {
    /// The store path of its toplevel's derivation.
    system: String,
    /// What its modules require of the accounts.
    requirements: Required,
}

/// `locket.requirements` of a host's system (`nix/lib/requires.nix`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Required {
    names: Vec<String>,
    records: Vec<RequiredRecord>,
    buckets: BTreeMap<String, RequiredBucket>,
    tcp: Vec<u16>,
    udp: Vec<u16>,
    secrets: Opened,
}

/// A record a host's modules state.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequiredRecord {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    value: String,
}

/// A bucket a host's modules state.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequiredBucket {
    provider: String,
    settings: BTreeMap<String, String>,
}

impl Required {
    /// Returns what the host `host`, which takes the modules `modules`, requires, each secret it
    /// reads with the file of `files` that holds it; and the notes of the secrets its users read
    /// that no file holds.
    fn requirements(
        self,
        host: &Name,
        modules: &[String],
        files: &BTreeSet<SecretFile>,
    ) -> Result<(Requirements, Vec<Note>), Error> {
        let records: Vec<Record> = self
            .records
            .into_iter()
            .map(|record| {
                let kind: Kind = record.kind.parse().map_err(|_| Error::Invalid {
                    what: "record type",
                    value: record.kind.clone(),
                })?;
                Ok(Record {
                    name: record.name,
                    kind,
                    value: record.value,
                })
            })
            .collect::<Result<_, Error>>()?;
        let (secrets, notes) = secrets::read(host, modules, &self.secrets, files)?;
        let mut buckets: BTreeMap<String, Vec<Bucket>> = BTreeMap::new();
        for (name, bucket) in self.buckets {
            let stated = Bucket {
                name,
                settings: bucket.settings,
            };
            buckets.entry(bucket.provider).or_default().push(stated);
        }
        let ports = Ports {
            tcp: self.tcp,
            udp: self.udp,
        };
        let requirements = Requirements {
            names: self.names,
            records,
            buckets,
            ports,
            secrets,
        };
        Ok((requirements, notes))
    }
}

/// Returns what the locket's files evaluate to: each host of `arguments` with the system
/// [`DERIVATIONS`] printed in `json` and what its modules require, each secret it reads
/// with the file of `files`, the locket's sealed files, that holds it; each component of `stated`
/// with what it holds of it and its derivation, where `arguments` has the component built; and
/// the notes of the evaluation, each file no host reads and no component of `manifest` states
/// among them.
///
/// # Errors
///
/// Returns [`Error::Invalid`] where nix printed what does not parse, or lacks a host or a
/// component of `arguments`, and [`Error::Unsealed`] and [`Error::SealedTwice`] for a sealed
/// secret a host reads that no file, or two files, it may be read from hold.
pub fn evaluated(
    manifest: &Manifest,
    arguments: &Arguments<'_>,
    json: &[u8],
    mut stated: BTreeMap<Name, Stated>,
    files: &BTreeSet<SecretFile>,
) -> Result<Evaluated, Error> {
    let mut printed: Printed = parse("evaluation of the derivations", json)?;
    let lacks = |name: &str| Error::Invalid {
        what: "evaluation of the derivations",
        value: format!("no derivation of `{name}`"),
    };
    let derivation = |path: String, platform: Platform| -> Result<Derivation, Error> {
        let path: StorePath = path.parse().map_err(|_| Error::Invalid {
            what: "derivation",
            value: path,
        })?;
        Ok(Derivation { path, platform })
    };
    let mut evaluated = Evaluated::default();
    for (&name, host) in &arguments.hosts {
        let PrintedHost {
            system,
            requirements,
        } = printed.hosts.remove(name).ok_or_else(|| lacks(name))?;
        let system = derivation(system, host.platform)?;
        let (requirements, notes) = requirements.requirements(name, host.modules, files)?;
        evaluated.notes.extend(notes);
        let host = Host {
            system,
            requirements,
        };
        evaluated.hosts.insert(name.clone(), host);
    }
    let read = evaluated
        .hosts
        .values()
        .flat_map(|host| &host.requirements.secrets);
    let unread = secrets::unread(manifest, files, read);
    evaluated.notes.extend(unread);
    for (&name, component) in &arguments.components {
        let path = printed.components.remove(name).ok_or_else(|| lacks(name))?;
        let Stated { world, text, .. } = stated.remove(name).ok_or_else(|| lacks(name))?;
        let derivation = Some(derivation(path, component.platform)?);
        let component = Component {
            derivation,
            world,
            requirements: text,
        };
        evaluated.components.insert(name.clone(), component);
    }
    for (name, Stated { world, text, .. }) in stated {
        let component = Component {
            derivation: None,
            world,
            requirements: text,
        };
        evaluated.components.insert(name, component);
    }
    Ok(evaluated)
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
    use locket::schema::deploy::Secret;

    use super::*;

    /// A locket of a Linux host that builds, with modules and the components `nix`, which
    /// builds, and `site`, which listens; and a Mac with none.
    const LOCKET: &str = r#"
        name = "home"
        stores = ["exeter"]

        [hosts.exeter]
        platform = "x86_64-linux"
        modules = ["base"]

        [hosts.laptop]
        platform = "aarch64-darwin"

        [components.nix]
        hosts = ["exeter"]

        [components.site]
        source = "site"
        hosts = ["exeter", "laptop"]
        settings = { http = "80" }
    "#;

    fn manifest() -> Manifest {
        LOCKET.parse().expect("the locket's file")
    }

    fn stated(text: &str) -> Stated {
        let requirements = text.parse().expect("a component's file");
        Stated {
            world: World::default(),
            requirements,
            text: text.to_owned(),
        }
    }

    /// What `nix` and `site` state.
    fn components() -> BTreeMap<Name, Stated> {
        let nix =
            "memory = \"64 MiB\"\n[grants]\ntopics = { \"locket:derivation@1\" = [\"watch\"] }";
        let site = "memory = \"64 MiB\"\n[grants]\nsockets = { listen = [443, \"http\"] }";
        BTreeMap::from([
            (Name::from_static("nix"), stated(nix)),
            (Name::from_static("site"), stated(site)),
        ])
    }

    #[test]
    fn the_components_are_named_by_the_input_that_provides_each() {
        let json = serde_json::to_value(sources(&manifest())).expect("JSON");
        assert_eq!(
            json,
            serde_json::json!({ "nix": { "source": null }, "site": { "source": "site" } })
        );
    }

    #[test]
    fn a_host_s_system_admits_its_components_ports_and_each_component_builds_where_a_builder_runs()
    {
        let manifest = manifest();
        let arguments = derivations(&manifest, &components()).expect("the arguments");
        let json = serde_json::to_value(&arguments).expect("JSON");
        assert_eq!(
            json,
            serde_json::json!({
                "hosts": { "exeter": { "platform": "x86_64-linux", "modules": ["base"], "listen": [80, 443] } },
                "components": {
                    "site": { "source": "site", "platform": "x86_64-linux" },
                },
            })
        );
    }

    #[test]
    fn a_system_or_a_component_no_builder_builds_is_refused() {
        let mut mac = manifest();
        for (name, host) in &mut mac.hosts {
            if name.as_str() == "laptop" {
                host.modules = Some(vec!["base".into()]);
            }
        }
        assert!(
            matches!(derivations(&mac, &components()), Err(Error::NoBuilder(host)) if host == "laptop")
        );
        let mut unbuilt = components();
        unbuilt.insert(Name::from_static("nix"), stated("memory = \"64 MiB\""));
        let mut files = manifest();
        files
            .hosts
            .values_mut()
            .for_each(|host| host.modules = None);
        assert!(
            matches!(derivations(&files, &unbuilt), Err(Error::NoBuilder(component)) if component == "site")
        );
    }

    #[test]
    fn a_component_with_no_directory_is_refused() {
        let mut lacking = components();
        lacking.remove("site");
        assert!(matches!(
            derivations(&manifest(), &lacking),
            Err(Error::Invalid { .. })
        ));
    }

    #[test]
    fn the_command_applies_a_function_of_the_flake_s_output_to_a_nix_string() {
        let command = command("/locket", DERIVATIONS, &serde_json::json!({ "a": "${b}" }));
        expect![[r#"
            [
                "--extra-experimental-features",
                "flakes",
                "eval",
                "--json",
                "/locket#locket",
                "--apply",
                "locket: locket.derivations (builtins.fromJSON \"{\\\"a\\\":\\\"\\${b}\\\"}\")",
            ]
        "#]]
        .assert_debug_eq(&command);
    }

    #[test]
    fn a_directory_is_read_relative_to_the_store_and_one_outside_it_is_refused() {
        let json =
            br#"{ "nix": "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-source/components/nix" }"#;
        let directories = directories(json).expect("the directories");
        assert_eq!(
            directories["nix"],
            "0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-source/components/nix"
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

    #[test]
    fn what_nix_prints_is_each_host_s_system_and_requirements_and_each_component_s_derivation() {
        let manifest = manifest();
        let arguments = derivations(&manifest, &components()).expect("the arguments");
        let json = serde_json::json!({
            "hosts": { "exeter": {
                "system": "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-nixos-system-exeter.drv",
                "requirements": {
                    "names": ["mail.example.org"],
                    "records": [{ "name": "example.org", "type": "MX", "value": "10 mail.example.org" }],
                    "buckets": { "backup": { "provider": "google-cloud", "settings": { "class": "cold" } } },
                    "tcp": [25, 80, 443],
                    "udp": [],
                    "secrets": {
                        "services": ["resend-key"],
                        "users": { "dyl": ["git-token"] },
                    },
                },
            } },
            "components": {
                "site": "/nix/store/2c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-site.drv",
            },
        });
        let json = serde_json::to_vec(&json).expect("JSON");
        let resend: SecretFile = "modules/base/mail/secrets/resend-key.secret"
            .parse()
            .expect("a file");
        let files = BTreeSet::from([resend.clone()]);
        let evaluation =
            evaluated(&manifest, &arguments, &json, components(), &files).expect("the evaluation");
        let exeter = &evaluation.hosts["exeter"];
        let system = "/nix/store/0c7ydlc0aa2fmg4mx2xpkwlmx42xv1sx-nixos-system-exeter.drv";
        assert_eq!(
            exeter.system,
            Derivation {
                path: StorePath(system.into()),
                platform: Platform::X86_64Linux
            }
        );
        let requirements = Requirements {
            names: vec!["mail.example.org".into()],
            records: vec![Record {
                name: "example.org".into(),
                kind: Kind::Mx,
                value: "10 mail.example.org".into(),
            }],
            secrets: vec![Secret {
                name: "resend-key".parse().expect("a name"),
                user: None,
                file: resend.clone(),
            }],
            buckets: BTreeMap::from([(
                "google-cloud".to_owned(),
                vec![Bucket {
                    name: "backup".into(),
                    settings: BTreeMap::from([("class".into(), "cold".into())]),
                }],
            )]),
            ports: Ports {
                tcp: vec![25, 80, 443],
                udp: Vec::new(),
            },
        };
        assert_eq!(exeter.requirements, requirements);
        let unsealed = Note::Unsealed {
            host: Name::from_static("exeter"),
            user: "dyl".parse().expect("a user"),
            secret: "git-token".parse().expect("a name"),
        };
        assert_eq!(evaluation.notes, [unsealed]);
        assert_eq!(evaluation.hosts.keys().collect::<Vec<_>>(), ["exeter"]);
        let site = &evaluation.components["site"];
        assert_eq!(
            site.derivation
                .as_ref()
                .map(|derivation| derivation.platform),
            Some(Platform::X86_64Linux)
        );
        assert_eq!(site.requirements, components()["site"].text);
        assert_eq!(
            evaluation.components["nix"].derivation, None,
            "a component of the release is not built"
        );
        let lacking = serde_json::to_vec(&serde_json::json!({ "hosts": {}, "components": {} }))
            .expect("JSON");
        assert!(matches!(
            evaluated(&manifest, &arguments, &lacking, components(), &files),
            Err(Error::Invalid { .. })
        ));
    }
}
