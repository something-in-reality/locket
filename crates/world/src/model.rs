//! The world model — the single internal contract of the repo.
//!
//! Flow, one direction only:
//!
//! ```text
//! clusters/<c>.toml + hosts/ + features/   (human-written declarations)
//!        │
//!        ▼  `palm` — the one reader: walk, validate, derive, enumerate
//! world.json                               (generated, committed, never hand-edited)
//!        │
//!        ▼  palm/nix/world.nix — the one interpreter
//! nixosConfigurations                      (closures)
//! ```
//!
//! `Manifest` is what a human writes; `World` is what Nix consumes. The world
//! is *complete*: every config leaf and home file is enumerated here, so the
//! Nix side never discovers anything — it interprets exactly what it is handed.

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Schema version of `world.json`. Bump on breaking change.
/// v1: leaves carry a `kind` (package | module) instead of a bare path.
/// v2: homes/sealed are one flat `Placement` list (absolute dst, owner,
///     group, dirs); sealed_system folded in.
pub const WORLD_VERSION: u32 = 2;

// ---------------------------------------------------------------------------
// Names: parse, don't validate. A name that exists is a name that fits its
// grammar — the constraint lives in the type, checked at deserialization.

fn lower_kebab(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

macro_rules! name_type {
    ($(#[$doc:meta])* $name:ident, $check:expr, $grammar:literal) => {
        $(#[$doc])*
        #[derive(
            Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize,
        )]
        #[serde(try_from = "String")]
        pub struct $name(String);

        impl TryFrom<String> for $name {
            type Error = anyhow::Error;
            fn try_from(s: String) -> Result<Self> {
                #[allow(clippy::redundant_closure_call)]
                if ($check)(&s) {
                    Ok(Self(s))
                } else {
                    bail!("`{s}` is not a valid {} ({})", stringify!($name), $grammar);
                }
            }
        }

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        // `Ord` derives from the inner `String`, which orders as its `str`,
        // so borrowing as `str` keeps map lookups consistent — a
        // `BTreeMap<$name, _>` can be indexed by `&str` without allocating.
        impl std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }
    };
}

name_type!(
    /// A host's roster name.
    HostName,
    lower_kebab,
    "^[a-z0-9-]+$"
);

name_type!(
    /// A machine-class profile: `hardware/<name>.nix` in the data repo.
    ProfileName,
    lower_kebab,
    "^[a-z0-9-]+$"
);

name_type!(
    /// A feature path under `features/`, e.g. `dev` or `users/dyl`.
    FeaturePath,
    |s: &str| s.split('/').all(lower_kebab),
    "^[a-z0-9-]+(/[a-z0-9-]+)*$"
);

name_type!(
    /// An app component's name, as a host's `components` list names it —
    /// resolved to `components/<name>.wasm` in the data repo.
    ComponentName,
    |s: &str| s.starts_with(|c: char| c.is_ascii_lowercase()) && lower_kebab(s),
    "^[a-z][a-z0-9-]*$"
);

// ---------------------------------------------------------------------------
// Manifest: clusters/<name>.toml, exactly as written.

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Cluster-wide policy. The baseline featureset lives here as data, not
    /// as names hardcoded in palm — palm injects no feature of its own.
    #[serde(default)]
    pub cluster: ClusterDefaults,
    pub hosts: BTreeMap<HostName, ManifestHost>,
}

/// `[cluster]` — what holds for every host in the cluster.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterDefaults {
    /// Features every host carries (e.g. `base`, `runtime`). Worldgen
    /// prepends these to each host's declared features and validates them
    /// against the repo like any other feature.
    #[serde(default)]
    pub baseline: Vec<FeaturePath>,
}

#[derive(Debug, Deserialize)]
pub struct ManifestHost {
    /// Machine-class override: `hardware/<name>.nix` in the data repo.
    /// Ordinary hosts carry no profile — boot facts derive from the facter
    /// report; a profile exists when a machine genuinely deviates.
    pub hardware: Option<ProfileName>,
    /// Feature paths under `features/`, e.g. `dev` or `users/dyl`. The
    /// cluster baseline (`[cluster] baseline`) is prepended by worldgen and
    /// must not be repeated here.
    pub features: Vec<FeaturePath>,
    /// The machine's existence as a cloud resource, when a provider owns
    /// it. Rendered to OpenTofu by palm; absent for physical hardware.
    pub cloud: Option<CloudDecl>,
    /// App components placed on this host. Worldgen resolves each name to
    /// an artifact in the data repo.
    #[serde(default)]
    pub components: Vec<ComponentName>,
    /// Per-feature argument tables: `[hosts.<h>.<feature>]`. Captured by
    /// flatten, so validation must check every key names a declared feature.
    #[serde(flatten)]
    pub settings: BTreeMap<String, toml::Value>,
}

/// `[hosts.<h>.cloud]` — what must exist before an OS can: the machine
/// itself, sized and keyed. The image is not declared; bootstrap owns OS
/// identity, the provider only guarantees a reachable fresh box.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudDecl {
    /// Provider name; `digitalocean` is the one rendered today.
    pub provider: String,
    pub size: String,
    pub region: String,
}

/// The `relay` feature's settings (`[hosts.<h>.relay]`): the cluster's relay
/// lives on whichever host declares it. One typed shape, parsed from the
/// untyped settings table once — worldgen reads the relay URL from it and
/// cloud reads the DNS record, neither poking raw string keys (other keys,
/// e.g. `contact`, are the feature's own and ignored here).
#[derive(Debug, Deserialize)]
pub struct RelaySettings {
    /// The relay's fully-qualified domain, e.g. `relay.012.dev`.
    pub domain: String,
    // No `deny_unknown_fields`: the [relay] table also carries the feature's
    // own keys (contact, …) that this view does not model and must ignore.
}

impl ManifestHost {
    /// The relay this host declares, if any, parsed from its settings. A
    /// malformed `[relay]` table is a read-time error, not a silent skip.
    pub fn relay(&self) -> Result<Option<RelaySettings>> {
        self.settings
            .get("relay")
            .map(|v| RelaySettings::deserialize(v.clone()))
            .transpose()
            .context("parsing the [relay] settings table")
    }
}

/// The first name that appears twice. A repeated feature double-places every
/// leaf and home file it carries; a repeated component resolves to two
/// entries claiming the same ALPN — both are refused at read time rather than
/// silently doubled.
fn first_duplicate<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut seen = std::collections::BTreeSet::new();
    names.into_iter().find(|name| !seen.insert(*name))
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let manifest: Manifest = toml::from_str(text).context("parsing cluster manifest")?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Invariants the types can't express alone: relations between fields.
    /// Name grammars live in the name types and are enforced at parse.
    fn validate(&self) -> Result<()> {
        if self.hosts.is_empty() {
            bail!("cluster declares no hosts");
        }
        if let Some(dup) = first_duplicate(self.cluster.baseline.iter().map(|f| f.as_str())) {
            bail!("cluster baseline lists `{dup}` twice");
        }
        for (host, decl) in &self.hosts {
            if let Some(dup) = first_duplicate(decl.features.iter().map(|f| f.as_str())) {
                bail!("host `{host}`: feature `{dup}` is listed twice");
            }
            if let Some(dup) = first_duplicate(decl.components.iter().map(|c| c.as_str())) {
                bail!("host `{host}`: component `{dup}` is placed twice");
            }
            for key in decl.settings.keys() {
                if !decl.features.iter().any(|f| f.as_str() == key) {
                    bail!(
                        "host `{host}`: settings table `[hosts.{host}.{key}]` \
                         names no declared feature (features: {:?})",
                        decl.features
                    );
                }
            }
            for f in &decl.features {
                if self.cluster.baseline.contains(f) {
                    bail!(
                        "host `{host}`: `{f}` is in the cluster baseline — \
                         drop it from this host's features"
                    );
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Bootstrap: clusters/<name>.bootstrap.toml — transport plumbing, quarantined.

/// SSH deploy targets, one per host — rung (a) of the transport ladder,
/// kept out of the manifest and the world so addresses never become part
/// of the cluster's shape. The file dies when mesh-native deploy lands.
/// `local` names the machine palm runs on.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bootstrap {
    /// host → SSH target (`user@address`), or `local` for the machine palm
    /// runs on.
    #[serde(default)]
    pub targets: BTreeMap<HostName, String>,
    /// SSH jump host every remote hop routes through — for operator
    /// networks whose middleboxes mangle direct flows. Transport
    /// bodge-data like everything in this file; dies with it.
    pub jump: Option<String>,
}

impl Bootstrap {
    pub fn parse(text: &str) -> Result<Self> {
        toml::from_str(text).context("parsing bootstrap targets")
    }

    /// Looks up a host's transport target.
    pub fn target_of(&self, host: &str) -> Option<&str> {
        self.targets.get(host).map(String::as_str)
    }

    /// Every target names a declared host; `local` only fits a member —
    /// the operator's machine cannot kexec itself into an installer.
    pub fn validate(&self, world: &World) -> Result<()> {
        for (host, target) in &self.targets {
            let Some(declared) = world.hosts.get(host.as_str()) else {
                bail!(
                    "bootstrap target `{host}` names no host in cluster `{}`",
                    world.cluster
                );
            };
            if target == "local" && declared.is_fresh() {
                bail!(
                    "host `{host}` is fresh but targeted `local` — bootstrap needs a remote target"
                );
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// World: world.json, fully explicit, the only thing Nix reads.

#[derive(Debug, Serialize, Deserialize)]
pub struct World {
    pub version: u32,
    pub cluster: String,
    /// URL of the cluster's relay, derived from the `relay` feature's
    /// settings on whichever host declares it. None until a relay exists.
    pub relay_url: Option<String>,
    /// The fleet's store-signing public key (`cache.pub`, minted by palm
    /// from the seed). Members trust closures signed by its secret half.
    #[serde(default)]
    pub cache_key: Option<String>,
    /// The operator's iroh public key (`operator.pub`, minted by palm).
    /// The relay's allowlist admits the role beside the members.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
    pub hosts: BTreeMap<String, WorldHost>,
}

/// A file placed onto a host: repo-relative `src` lands at the absolute
/// `dst`, owned by `owner:group`, with `dirs` (its ancestor directories,
/// absolute) created and owned the same. palm resolves destination and
/// ownership here — for a home tree, `dst` under the user's home; for a
/// `system/` tree, an absolute system path — so the interpreter places what
/// it is handed and decides nothing. The same shape serves a symlinked file
/// and a decrypted secret; only the placement operation differs.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub src: String,
    pub dst: String,
    pub owner: String,
    pub group: String,
    /// Ancestor directories to create (absolute), owned like the file.
    /// Always present — empty when the destination sits at the tree root.
    #[serde(default)]
    pub dirs: Vec<String>,
}

/// The directory a host's sealed ciphertexts live in, repo-relative. The one
/// place the sealing convention names this directory: `sealed_blob`,
/// `sealed_source`, the source-hash manifest, and the prune walk all build on
/// it, so renaming it is a single edit.
pub fn sealed_dir(host: &str) -> String {
    format!("hosts/{host}/sealed")
}

/// The committed path of a host's sealed ciphertext for a repo-relative
/// `source`: the per-host `.age` blob under `sealed_dir`. Worldgen emits it as
/// a sealed placement's `src`; the inverse `sealed_source` recovers the
/// plaintext source to reseal it. Defining both here keeps the producer and
/// consumer from disagreeing.
pub fn sealed_blob(host: &str, source: &str) -> String {
    format!("{}/{source}.age", sealed_dir(host))
}

/// The repo-relative source a host's sealed blob was made from, or `None` when
/// `blob` is not under the host's `sealed_dir`. The inverse of `sealed_blob`.
pub fn sealed_source<'a>(host: &str, blob: &'a str) -> Option<&'a str> {
    blob.strip_prefix(&format!("{}/", sealed_dir(host)))?
        .strip_suffix(".age")
}

/// A config leaf, classified by palm at read time so the interpreter never
/// branches on a leaf's contents:
///   - `Package` — a bare leaf (an empty file, or one whose only expression
///     is `{ }`): install `pkgs.<name>`, where `name` is the file stem, or
///     the parent directory when the leaf is `default.nix`.
///   - `Module` — a leaf carrying configuration: import the path and route
///     its `system.`/`nixos.` fragments.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Leaf {
    Package { name: String },
    Module { path: String },
}

/// An account on a host, declared by a `users/<name>` feature whose
/// `default.nix` carries `user = {…}`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Account {
    pub name: String,
    /// Repo-relative path of the account leaf.
    pub leaf: String,
}

/// An app component a host serves, resolved to its artifact.
#[derive(Debug, Serialize, Deserialize)]
pub struct WorldComponent {
    pub name: String,
    /// Repo-relative path of the wasm artifact.
    pub path: String,
}

/// Boot facts derived from the facter report: the one disk a system can
/// install to, the firmware the installer booted under, and the disk's
/// own driver stack (initrd must carry it to mount root — builtins
/// resolve to nothing, modules ride along). Hosts with a declared
/// hardware profile carry none — the profile owns boot.
#[derive(Debug, Serialize, Deserialize)]
pub struct Boot {
    pub device: String,
    pub firmware: Firmware,
    pub modules: Vec<String>,
}

/// How the machine boots — observed in the installer, never transcribed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Firmware {
    Efi,
    Bios,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorldHost {
    /// From `hosts/<h>/facter.json` — the observed hardware truth.
    /// `None` means the host is fresh: declared and deployable-to, with no
    /// hardware report observed yet.
    pub system: Option<String>,
    /// The complete feature list: the cluster baseline followed by this
    /// host's declared features. The interpreter receives it verbatim.
    pub features: Vec<String>,
    /// Accounts declared by this host's `users/<name>` features.
    pub accounts: Vec<Account>,
    pub settings: serde_json::Map<String, serde_json::Value>,
    /// The host's iroh public key, from `hosts/<h>/id.pub` when present.
    pub endpoint: Option<String>,
    /// Boot facts from the facter report; absent for fresh hosts and for
    /// hosts whose declared hardware profile owns boot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot: Option<Boot>,
    /// Every config leaf, in merge order (hardware record first, then
    /// features in declared order), each classified as a package or a module.
    pub leaves: Vec<Leaf>,
    /// Files symlinked into place from the store, destinations resolved to
    /// absolute paths (a feature's home tree applies to every human user; a
    /// user's own `users/<u>/home` applies to them alone).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub homes: Vec<Placement>,
    /// Sealed secrets — ciphertext under `hosts/<h>/sealed/` — decrypted to
    /// their resolved destination at activation with the host's identity.
    /// Home-tree `.secret`s resolve under the user's home; `system/`-tree
    /// `.secret`s to an absolute system path. One mechanism, one module.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sealed: Vec<Placement>,
    /// App components this host serves, each behind its own ALPN. Absent
    /// when the host declares none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<WorldComponent>,
}

impl WorldHost {
    /// A fresh host: declared and deployable-to, with no hardware report
    /// observed yet. `system` is the report's only trace, so the
    /// fresh-vs-member distinction is named here rather than re-derived as a
    /// bare `Option` probe at every call site.
    pub fn is_fresh(&self) -> bool {
        self.system.is_none()
    }
}

impl World {
    /// Stable, diff-friendly rendering; world.json is committed. The schema
    /// gate lives at the one reader (`nix/world.nix`): nothing in Rust reads
    /// world.json back, so a parse-side check would guard a path with no
    /// callers while the real reader bypassed it.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self).context("serializing world")? + "\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_parse_on_a_host() {
        let manifest = Manifest::parse(
            r#"
            [hosts.vm]
            hardware = "vm"
            features = ["dev"]
            components = ["hello-app"]
            "#,
        )
        .unwrap();
        let host = manifest.hosts.values().next().unwrap();
        assert_eq!(host.components.len(), 1);
        assert_eq!(host.components[0].as_str(), "hello-app");
    }

    #[test]
    fn component_names_fit_the_grammar() {
        for bad in ["Hello", "-app", "1app", "app_one", ""] {
            assert!(
                Manifest::parse(&format!(
                    "[hosts.vm]\nhardware = \"vm\"\nfeatures = []\ncomponents = [\"{bad}\"]"
                ))
                .is_err(),
                "`{bad}` should be rejected"
            );
        }
    }

    #[test]
    fn validate_refuses_a_duplicate_component() {
        let err = Manifest::parse(
            "[hosts.vm]\nhardware = \"vm\"\nfeatures = []\ncomponents = [\"app\", \"app\"]",
        )
        .unwrap_err();
        assert!(err.to_string().contains("twice"), "{err:#}");
    }
}
