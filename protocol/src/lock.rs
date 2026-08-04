//! The lock: `clusters/<c>/cluster.lock`, the agreement between the Rust that
//! authors it (`palm apply`) and the Nix that reads it (compose) — JSON,
//! because one side of the agreement is Nix. It stores resolutions, never
//! derivations: the nixpkgs revision, the tree's content hash, and what the
//! declaration renders to. Everything computable from the seed stays out, as
//! does anything a module already declares. Topology travels on the log —
//! `release` derives it and publishes it in `Build`, and compose takes it as
//! an injected argument beside the lock.

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::Layout;

/// The whole lock. Unknown keys refuse: a key this schema does not name is
/// either drift or a hand edit, and both are errors.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lock {
    pub cluster: String,
    /// The data repo's git url, verbatim from `[cluster] repo` — where the
    /// builder fetches BUILD revisions. Declared intent carried in the lock, the
    /// way the service tables do; never derived from a checkout's remotes.
    pub repo: String,
    /// The nixpkgs pin — the resolution of the manifest's branch name, moved
    /// here from the data repo's deleted flake. The cluster's hosts build
    /// from this pin; palm's own binaries build from belmont's.
    pub nixpkgs: NixpkgsPin,
    /// The tree pin: the recursive NAR hash of the three roots (`features/`,
    /// `settings/`, `users/`), `.secret` files included — sealed bytes are part
    /// of the closure like any other file.
    pub tree: TreePin,
    /// The disk layout, for the module that mounts the pool and grows it on
    /// first boot. Declared once in this crate; rendered here so image
    /// assembly and the mounting module read one copy.
    pub layout: Layout,
    /// `[cluster.services]`, projected: what the cluster is, and where.
    #[serde(default, skip_serializing_if = "Services::is_empty")]
    pub services: Services,
    /// `[cluster.app-services]`, projected: what apps consume.
    #[serde(
        default,
        rename = "app-services",
        skip_serializing_if = "AppServices::is_empty"
    )]
    pub app_services: AppServices,
    pub hosts: BTreeMap<String, Host>,
}

/// The locked nixpkgs: a complete `fetchTree` node plus the branch it
/// resolved from. `check` holds `branch` to the manifest; compose strips it
/// and feeds the node to `fetchTree`, which verifies the hash — the same
/// injection point the tree pin uses, so a test can substitute a path node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NixpkgsPin {
    #[serde(rename = "type")]
    pub kind: NixpkgsSource,
    pub owner: String,
    pub repo: String,
    /// The declared branch (`nixos-25.11`) — recorded so a branch change in
    /// the manifest is visible against the lock without network.
    pub branch: String,
    pub rev: String,
    #[serde(rename = "narHash")]
    pub nar_hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NixpkgsSource {
    Github,
}

impl NixpkgsPin {
    /// The one nixpkgs there is: a branch of `nixos/nixpkgs` on github,
    /// resolved to `rev` with `nar_hash`.
    pub fn github(branch: String, rev: String, nar_hash: String) -> Self {
        NixpkgsPin {
            kind: NixpkgsSource::Github,
            owner: "nixos".into(),
            repo: "nixpkgs".into(),
            branch,
            rev,
            nar_hash,
        }
    }
}

/// The tree pin, shaped as the integrity half of a `fetchTree` path node.
/// The committed lock holds only the hash — a store path is machine-local
/// and collectable. At build time palm re-materialises the roots and injects
/// the store path; `fetchTree` verifies it against this hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreePin {
    /// Always `"path"` — the `fetchTree` node type the injected path completes.
    #[serde(rename = "type")]
    pub kind: TreeKind,
    #[serde(rename = "narHash")]
    pub nar_hash: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TreeKind {
    Path,
}

impl TreePin {
    pub fn of(nar_hash: String) -> Self {
        TreePin {
            kind: TreeKind::Path,
            nar_hash,
        }
    }
}

/// The mandatory services — a cluster without these is not one, though a
/// lock may momentarily hold fewer while a cluster is being stood up.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Services {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<ServiceHosts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<ObjectService>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builder: Option<BuilderService>,
}

impl Services {
    fn is_empty(&self) -> bool {
        self.log.is_none() && self.object.is_none() && self.builder.is_none()
    }
}

/// The optional services — required only by what an app consumes.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppServices {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<ServiceHosts>,
}

impl AppServices {
    fn is_empty(&self) -> bool {
        self.database.is_none()
    }
}

/// A service's placement: the hosts that run it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceHosts {
    pub hosts: Vec<String>,
}

/// The object store: its replicas and the days a tombstoned object is kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectService {
    pub hosts: Vec<String>,
    /// Kebab, as the declaration writes it and as the nix module reads it:
    /// one spelling from `cluster.toml` through the lock to `nix/`.
    #[serde(rename = "grace-days")]
    pub grace_days: u32,
}

/// The builder: its hosts and the knobs its builds run under.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuilderService {
    pub hosts: Vec<String>,
    /// nix `--max-jobs`: concurrent derivations.
    pub jobs: u32,
    /// nix `--cores`: cores per derivation; 0 gives each job the machine.
    pub cores: u32,
}

/// A host as the lock states it: the three roots' selections by top-level
/// name, the placed files, and nothing a module could declare itself.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// The nix double (`aarch64-linux`), derived from the declared
    /// architecture — Nix consumes the double and the manifest never writes
    /// one down.
    pub system: String,
    pub placement: Placement,
    /// The cloud image this host is stood up from. A metal host never has
    /// one — palm writes its disk directly — and a cloud host has one from
    /// the first apply that found a built disk to resolve it from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<Image>,
    /// Top-level names under `features/`; Nix resolves each — the module
    /// walk and the `pkgs.<name>` leaf convention are the composer's.
    pub features: Vec<String>,
    /// Top-level names under `settings/`.
    pub settings: Vec<String>,
    /// Top-level names under `users/`: the non-root users on the host. A user
    /// here implies no persisted home; `users/<name>` declares what survives.
    pub users: Vec<String>,
    /// Files placed from the tree: a feature's `home/` placed for each user,
    /// a `users/<name>/home/` placed for that user, a `root/` tree at the
    /// absolute path. Owner comes from the tree, never a declaration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<File>,
}

/// One placed file. `src` is tree-relative (into the pinned roots), `dst`
/// absolute, `dirs` the ancestors created and owned like the file. A
/// `secret` file's `src` bytes are age-sealed in the closure: activation
/// opens it into tmpfs and `dst` links there, so consumers see the same
/// path either way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub src: String,
    pub dst: String,
    pub owner: String,
    pub group: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
}

/// The image a cloud host's instance is created from: a resolution `palm
/// apply` records off the disk `palm build` wrote, exactly as it records the
/// nixpkgs revision a branch name resolved to. The name is the disk's
/// content, so holding it here is what makes the plan derive from the lock —
/// an instance is replaced when this line changes, and never because a
/// rebuild happened to leave different bytes on an operator's disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Image {
    /// `belmont-<cluster>-<host>-<hash>`: what the image is called wherever
    /// it is stored.
    pub name: String,
    /// The whole gigabytes that disk declares. Recorded so the plan renders
    /// from the lock alone — an apply whose image is already stored needs no
    /// artifact on disk at all — and read as the boot disk's minimum size.
    #[serde(rename = "size-gb")]
    pub size_gb: u64,
}

/// How a host comes into existence: a machine whose disk we write, or a
/// cloud instance under a named provider. Provider fields are the
/// provider's own — a shared grammar over one provider would be a mapping
/// designed against a single case — so palm makes no claim about what a key
/// means, and every value is carried as the string it renders to.
/// A declaration may write a number as a number; the provider's own reader
/// is where it becomes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    Metal,
    Cloud {
        provider: Provider,
        fields: BTreeMap<String, String>,
    },
}

/// The cloud providers palm composes and converges for, parsed where the
/// lock is: a placement naming any other provider is refused at the parse, so
/// every consumer downstream — the compose modules included — receives a
/// provider it implements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    Gcp,
}

/// The name each provider's `cloud` key carries — the wire spelling.
const GCP: &str = "gcp";

impl Provider {
    fn parse<E: serde::de::Error>(name: &str) -> Result<Self, E> {
        match name {
            GCP => Ok(Provider::Gcp),
            other => Err(E::custom(format!(
                "placement names cloud `{other}`; `{GCP}` is the one provider palm \
                 implements — fix the placement in cluster.toml and re-run palm apply"
            ))),
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Provider::Gcp => f.write_str(GCP),
        }
    }
}

impl Serialize for Provider {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Provider {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct ProviderVisitor;

        impl serde::de::Visitor<'_> for ProviderVisitor {
            type Value = Provider;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "a provider name")
            }

            fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<Provider, E> {
                Provider::parse(name)
            }
        }

        d.deserialize_str(ProviderVisitor)
    }
}

const METAL: &str = "metal";
/// The key that tags a cloud table, and names the provider.
const CLOUD: &str = "cloud";

impl Serialize for Placement {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Placement::Metal => s.serialize_str(METAL),
            Placement::Cloud { provider, fields } => {
                use serde::ser::SerializeMap;
                let mut map = s.serialize_map(Some(fields.len() + 1))?;
                map.serialize_entry(CLOUD, &provider.to_string())?;
                for (k, v) in fields {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}

/// One placement field's value, as the declaration writes it and the lock
/// carries it. A size is written as a number and a flag as a flag — the
/// grammar is the provider's, not TOML's — and each is carried as the string
/// the provider's reader parses. A structure is refused: a placement is flat.
struct Value(String);

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct ValueVisitor;

        impl serde::de::Visitor<'_> for ValueVisitor {
            type Value = self::Value;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "a string, a number or a boolean")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Value, E> {
                Ok(Value(v.to_string()))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Value, E> {
                Ok(Value(v.to_string()))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Value, E> {
                Ok(Value(v.to_string()))
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Value, E> {
                Ok(Value(v.to_string()))
            }
        }

        d.deserialize_any(ValueVisitor)
    }
}

impl<'de> Deserialize<'de> for Placement {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct PlacementVisitor;

        impl<'de> serde::de::Visitor<'de> for PlacementVisitor {
            type Value = Placement;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "\"{METAL}\" or a table tagged `{CLOUD}`")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Placement, E> {
                if value == METAL {
                    return Ok(Placement::Metal);
                }
                Err(E::custom(format!(
                    "placement = \"{value}\"; the one bare placement is \"{METAL}\" and a \
                     cloud host is a table tagged `{CLOUD}` — fix the placement in \
                     cluster.toml and re-run palm apply"
                )))
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Placement, M::Error> {
                let mut provider = None;
                let mut fields = BTreeMap::new();
                while let Some((key, Value(value))) = map.next_entry::<String, Value>()? {
                    if key == CLOUD {
                        provider = Some(Provider::parse(&value)?);
                    } else {
                        fields.insert(key, value);
                    }
                }
                let provider = provider.ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        "a placement table names no `{CLOUD}`; a cloud host tags its table \
                         `{CLOUD} = \"<provider>\"` — fix cluster.toml and re-run palm apply"
                    ))
                })?;
                Ok(Placement::Cloud { provider, fields })
            }
        }

        d.deserialize_any(PlacementVisitor)
    }
}

impl Lock {
    /// Parse a committed lock.
    pub fn parse(text: &str) -> Result<Self> {
        serde_json::from_str(text).context("parsing the lock")
    }

    /// Stable, diff-friendly rendering; the lock is committed, never hand
    /// edited.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self).context("rendering the lock")? + "\n")
    }

    /// The log hosts — empty when the cluster names none yet.
    pub fn log_hosts(&self) -> &[String] {
        self.services.log.as_ref().map_or(&[], |s| &s.hosts)
    }

    /// The object replicas — empty when the cluster names none yet.
    pub fn object_hosts(&self) -> &[String] {
        self.services.object.as_ref().map_or(&[], |s| &s.hosts)
    }

    /// The builder hosts — whose derived signing keys every host trusts, and
    /// empty while a cluster is being stood up.
    pub fn builder_hosts(&self) -> &[String] {
        self.services.builder.as_ref().map_or(&[], |s| &s.hosts)
    }

    /// Each cloud host's recorded image, by host — the resolutions
    /// re-authoring carries forward when there is no built disk to take a
    /// fresh one from.
    pub fn images(&self) -> BTreeMap<String, Image> {
        self.hosts
            .iter()
            .filter_map(|(name, host)| host.image.clone().map(|image| (name.clone(), image)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn lock() -> Lock {
        Lock {
            cluster: "dev".into(),
            repo: "https://github.com/012-dev/fixture.git".into(),
            nixpkgs: NixpkgsPin::github(
                "nixos-unstable".into(),
                "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".into(),
                "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=".into(),
            ),
            tree: TreePin::of("sha256-4f3xIn68Jy8HfE5XfPRkh6bifElJ4Fiw4c3AgvBZuSk=".into()),
            layout: Layout::declared(),
            services: Services {
                log: Some(ServiceHosts {
                    hosts: vec!["dev-3".into()],
                }),
                object: Some(ObjectService {
                    hosts: vec!["local-server".into()],
                    grace_days: 30,
                }),
                builder: Some(BuilderService {
                    hosts: vec!["local-server".into()],
                    jobs: 2,
                    cores: 4,
                }),
            },
            app_services: AppServices {
                database: Some(ServiceHosts {
                    hosts: vec!["dev-3".into()],
                }),
            },
            hosts: BTreeMap::from([(
                "dev-3".into(),
                Host {
                    system: "aarch64-linux".into(),
                    placement: Placement::Metal,
                    image: None,
                    features: vec!["dev".into(), "shell".into()],
                    settings: vec!["base".into()],
                    users: vec!["dyl".into()],
                    files: vec![File {
                        src: "users/dyl/home/.config/git/credentials".into(),
                        dst: "/home/dyl/.config/git/credentials".into(),
                        owner: "dyl".into(),
                        group: "users".into(),
                        dirs: vec!["/home/dyl/.config".into(), "/home/dyl/.config/git".into()],
                        secret: true,
                    }],
                },
            )]),
        }
    }

    /// The rendered JSON is the agreement — these key spellings are what
    /// compose reads, so a change here is a change to the interface.
    #[test]
    fn the_lock_renders_the_json_compose_reads() {
        let value = serde_json::to_value(lock()).unwrap();
        assert_eq!(
            value["repo"],
            json!("https://github.com/012-dev/fixture.git")
        );
        assert_eq!(
            value["nixpkgs"],
            json!({
                "type": "github",
                "owner": "nixos",
                "repo": "nixpkgs",
                "branch": "nixos-unstable",
                "rev": "e4bae1bd10c9c57b2cf517953ab70060a828ee6f",
                "narHash": "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=",
            })
        );
        assert_eq!(
            value["tree"],
            json!({
                "type": "path",
                "narHash": "sha256-4f3xIn68Jy8HfE5XfPRkh6bifElJ4Fiw4c3AgvBZuSk=",
            })
        );
        assert_eq!(value["hosts"]["dev-3"]["placement"], json!("metal"));
        assert_eq!(value["hosts"]["dev-3"]["system"], json!("aarch64-linux"));
        assert_eq!(value["hosts"]["dev-3"]["users"], json!(["dyl"]));
        assert_eq!(
            value["hosts"]["dev-3"].get("image"),
            None,
            "a metal host's disk is palm's to write, so it names no image"
        );
        assert_eq!(
            value["hosts"]["dev-3"]["files"][0]["secret"],
            json!(true),
            "a sealed file says so"
        );
        assert_eq!(value["services"]["object"]["grace-days"], json!(30));
        assert_eq!(value["app-services"]["database"]["hosts"], json!(["dev-3"]));
        // The layout is carried as repart sections (layout.rs pins the spelling).
        assert_eq!(
            value["layout"]["partitions"]["20-pool"]["Label"],
            json!("pool")
        );
    }

    #[test]
    fn the_lock_survives_its_own_rendering() {
        let rendered = lock().to_json().unwrap();
        assert_eq!(Lock::parse(&rendered).unwrap(), lock());
    }

    #[test]
    fn a_cloud_placement_is_a_tagged_table() {
        let placement = Placement::Cloud {
            provider: Provider::Gcp,
            fields: BTreeMap::from([
                ("machine-type".into(), "e2-small".into()),
                ("zone".into(), "us-central1-a".into()),
            ]),
        };
        let value = serde_json::to_value(&placement).unwrap();
        assert_eq!(
            value,
            json!({ "cloud": "gcp", "machine-type": "e2-small", "zone": "us-central1-a" })
        );
        let read: Placement = serde_json::from_value(value).unwrap();
        assert_eq!(read, placement);
    }

    /// The image is a resolution, spelled as one: the name the bytes give it
    /// and the size that sets the boot disk's minimum. It is part of the host
    /// entry, so what a plan is rendered from is what was committed.
    #[test]
    fn a_cloud_hosts_image_is_a_recorded_resolution() {
        let mut lock = lock();
        lock.hosts.insert(
            "cloud-1".into(),
            Host {
                system: "x86_64-linux".into(),
                placement: Placement::Cloud {
                    provider: Provider::Gcp,
                    fields: BTreeMap::from([
                        ("machine-type".into(), "e2-small".into()),
                        ("zone".into(), "us-central1-a".into()),
                    ]),
                },
                image: Some(Image {
                    name: "belmont-dev-cloud-1-9f86d081884c7d65".into(),
                    size_gb: 3,
                }),
                features: Vec::new(),
                settings: Vec::new(),
                users: Vec::new(),
                files: Vec::new(),
            },
        );
        let value = serde_json::to_value(&lock).unwrap();
        assert_eq!(
            value["hosts"]["cloud-1"]["image"],
            json!({ "name": "belmont-dev-cloud-1-9f86d081884c7d65", "size-gb": 3 })
        );
        let rendered = lock.to_json().unwrap();
        assert_eq!(Lock::parse(&rendered).unwrap(), lock);
    }

    #[test]
    fn a_placement_string_that_is_not_metal_is_refused() {
        let err = serde_json::from_value::<Placement>(json!("embedded")).unwrap_err();
        assert!(err.to_string().contains("metal"), "{err}");
    }

    /// The provider is parsed where the lock is: a placement naming a cloud
    /// palm does not implement dies at the parse, so compose and the apply
    /// sequence downstream receive a provider already validated.
    #[test]
    fn a_placement_naming_an_unknown_cloud_is_refused() {
        let err = serde_json::from_value::<Placement>(json!({ "cloud": "aws", "zone": "z" }))
            .unwrap_err();
        assert!(err.to_string().contains("gcp"), "{err}");
    }

    /// A placement field is the provider's own, and a declaration may write a
    /// number as one — every value is carried as the string the provider's
    /// reader parses, so the round trip is stable whichever grammar wrote it.
    /// A structure is refused: a placement is flat.
    #[test]
    fn a_placement_field_is_carried_as_a_string() {
        let placement: Placement = serde_json::from_value(
            json!({ "cloud": "gcp", "zone": "us-central1-a", "disk-gb": 40 }),
        )
        .unwrap();
        let Placement::Cloud { fields, .. } = &placement else {
            panic!("parsed {placement:?}")
        };
        assert_eq!(fields["disk-gb"], "40");

        let value = serde_json::to_value(&placement).unwrap();
        assert_eq!(value["disk-gb"], json!("40"));
        assert_eq!(
            serde_json::from_value::<Placement>(value).unwrap(),
            placement
        );

        assert!(
            serde_json::from_value::<Placement>(json!({ "cloud": "gcp", "zone": ["a"] })).is_err()
        );
    }

    #[test]
    fn a_cloudless_placement_table_is_refused() {
        let err =
            serde_json::from_value::<Placement>(json!({ "zone": "us-central1-a" })).unwrap_err();
        assert!(err.to_string().contains("names no `cloud`"), "{err}");
    }

    /// The invariant, checkable: the rendered lock names no endpoint, no key, no
    /// persist entry — those are derivations, and the lock refuses them by
    /// not having a key to put them under.
    #[test]
    fn an_unknown_key_is_refused() {
        for (context, patched) in [
            ("lock", r#"{"cluster":"dev","signing_key":"x"}"#.to_string()),
            ("host", {
                let mut v = serde_json::to_value(lock()).unwrap();
                v["hosts"]["dev-3"]["persist"] = json!(["/home/dyl"]);
                v.to_string()
            }),
        ] {
            assert!(
                Lock::parse(&patched).is_err(),
                "{context} accepted an unknown key"
            );
        }
    }

    #[test]
    fn service_hosts_answer_for_release() {
        let lock = lock();
        assert_eq!(lock.log_hosts(), ["dev-3"]);
        assert_eq!(lock.object_hosts(), ["local-server"]);
    }
}
