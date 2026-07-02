//! cluster — the cluster as data: its types and the one reader.
//!
//! Pure, effect-free. This crate is the single internal contract of the repo:
//! the types defined here (`Manifest` — what a human writes — and `Lock` —
//! what Nix consumes), plus `resolve`, the one reader that walks the data repo
//! and resolves the cluster into the lock. The cloud render lives in the
//! `cloud` crate; effects live with whichever shell hosts this library.
//!
//! Flow, one direction only:
//!
//! ```text
//! clusters/<c>/cluster.toml + features/            (human-written declarations)
//!        │
//!        ▼  `palm` — the one reader: walk, validate, derive, enumerate
//! clusters/<c>/lock                        (generated, committed, never hand-edited)
//!        │
//!        ▼  palm/nix/compose.nix — the one interpreter
//! nixosConfigurations                      (closures)
//! ```
//!
//! The lock is *facts + a pin*: identity, the feature projection, placements,
//! and a content-addressed pin to the feature tree. Config stays as real
//! `.nix` in that tree; the lock points at it by subpath, never inlines it.

pub mod resolve;

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{Context, Result, bail};
use identity::EndpointId;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Validated string newtypes: parse, don't validate. A value that exists is one
// that fits its grammar — the constraint lives in the type, checked at
// deserialization. Names, the tree subpaths, the system double, and the pin's
// store path and hash all ride this one macro.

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
                // `pad`, not `write_str`, so width and alignment flags apply —
                // the deploy report lines these up in a column.
                f.pad(&self.0)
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
    /// A feature path under `features/`, e.g. `dev` or `users/dyl`.
    FeaturePath,
    |s: &str| s.split('/').all(lower_kebab),
    "^[a-z0-9-]+(/[a-z0-9-]+)*$"
);

name_type!(
    /// A tree-relative path into the pinned feature tree, e.g.
    /// `features/security/default.nix`. Relative and `..`-free by construction,
    /// so it can only ever name a file *within* the pin compose dereferences.
    Subpath,
    |s: &str| {
        !s.is_empty()
            && !s.starts_with('/')
            && s.split('/').all(|c| !c.is_empty() && c != "..")
    },
    "a relative path with no `..` segments"
);

/// The nix system double a host's closure is built for — the one hardware
/// decision the manifest carries, known at the moment of action (the machine
/// bought, the droplet sized). Declared in full: nothing is implicit, and the
/// set is closed — buying a new kind of machine extends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum System {
    #[serde(rename = "x86_64-linux")]
    X86_64Linux,
    #[serde(rename = "aarch64-linux")]
    Aarch64Linux,
}

impl System {
    pub fn as_str(self) -> &'static str {
        match self {
            System::X86_64Linux => "x86_64-linux",
            System::Aarch64Linux => "aarch64-linux",
        }
    }
}

/// What the machine is, for the interpreter's platform module: bare metal
/// takes palm's one disk rule and boot contract; a cloud host is born from a
/// pre-formatted provider image and is never formatted. Derived from the
/// cloud declaration, never written by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Metal,
    Digitalocean,
}

// ---------------------------------------------------------------------------
// Manifest: clusters/<name>/cluster.toml, exactly as written.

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
    /// Features every host carries (e.g. `nix`, `network`, `runtime`).
    /// Resolution prepends these to each host's declared features and
    /// validates them against the repo like any other feature.
    #[serde(default)]
    pub baseline: Vec<FeaturePath>,
}

#[derive(Debug, Deserialize)]
pub struct ManifestHost {
    /// The system double the machine's closure is built for. Declared, not
    /// observed: you know it when you act.
    pub system: System,
    /// Feature paths under `features/`, e.g. `dev` or `users/dyl`. The
    /// cluster baseline (`[cluster] baseline`) is prepended at resolve time
    /// and must not be repeated here.
    pub features: Vec<FeaturePath>,
    /// The machine's existence as a cloud resource, when a provider owns
    /// it. Rendered to OpenTofu by palm; absent for physical hardware.
    pub cloud: Option<CloudDecl>,
    /// Per-feature argument tables: `[hosts.<h>.<feature>]`. Captured by
    /// flatten, so validation must check every key names a declared feature.
    #[serde(flatten)]
    pub settings: BTreeMap<String, toml::Value>,
}

/// `[hosts.<h>.cloud]` — what must exist before an OS can: the machine
/// itself, sized and placed. The image is not declared here; the seed image
/// is fixed, the provider only guarantees a reachable fresh box.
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
/// untyped settings table once — resolve reads the relay URL from it and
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
    /// The platform the cloud declaration implies; metal when there is none.
    /// A provider palm cannot render is refused at read time.
    pub fn platform(&self) -> Result<Platform> {
        match self.cloud.as_ref().map(|c| c.provider.as_str()) {
            None => Ok(Platform::Metal),
            Some("digitalocean") => Ok(Platform::Digitalocean),
            Some(other) => bail!("unknown cloud provider `{other}`"),
        }
    }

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
/// module and home file it carries; a repeated component resolves to two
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
// Lock: clusters/<c>/lock — facts + a pin; Nix reads it, then the pinned tree.

name_type!(
    /// A `/nix/store/…` path, as `nix store add` prints it.
    StorePath,
    |s: &str| s.starts_with("/nix/store/"),
    "a /nix/store/… path"
);

name_type!(
    /// An SRI NAR hash, as `nix hash path` prints it (`sha256-…`).
    NarHash,
    |s: &str| s.starts_with("sha256-") || s.starts_with("sha256:"),
    "an SRI hash, e.g. sha256-…"
);

/// A content-addressed pin to the feature tree: the recursive NAR hash of the
/// pinnable tree, shaped as the integrity half of a flake.lock `path` node
/// (`{ type = "path"; narHash; }`). The committed lock holds *only* the hash —
/// never a `/nix/store` path, which is machine-local and garbage-collectable,
/// so a committed lock that named one could not be rebuilt after a GC. At build
/// time palm re-materialises the tree from source and injects its store path,
/// completing the node `builtins.fetchTree` consumes; fetchTree verifies the
/// materialised tree against this hash. Identical content yields the identical
/// hash, so the pin is reproducible: palm regenerates the store path on demand.
///
/// The hash is write-only — held to be rendered for `fetchTree` to verify,
/// never read back — so the field is private behind `Pin::of`.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    #[serde(rename = "type")]
    kind: PinKind,
    #[serde(rename = "narHash")]
    nar_hash: NarHash,
}

/// The flake.lock node type. Only `path` exists today; the field pins the
/// `"type": "path"` discriminator `fetchTree` dispatches on.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PinKind {
    Path,
}

impl Pin {
    /// The pin for a tree: its recursive NAR hash, as `nix hash path` produces
    /// it. The store path is not recorded — palm re-derives it at build from the
    /// same content, so it need not (and must not) live in the committed lock.
    pub fn of(nar_hash: NarHash) -> Self {
        Pin {
            kind: PinKind::Path,
            nar_hash,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Lock {
    pub cluster: String,
    /// URL of the cluster's relay, derived from the `relay` feature's
    /// settings on whichever host declares it. None until a relay exists.
    pub relay_url: Option<String>,
    /// Content-addressed pin to the feature tree (`features/` + `hosts/`).
    /// `None` only in the pre-author draft `resolve` produces; the impure edge
    /// computes the pin and a committed lock always carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Pin>,
    pub hosts: BTreeMap<HostName, Host>,
}

/// A file placed onto a host: repo-relative `src` lands at the absolute `dst`,
/// owned by `owner:group`, with `dirs` (its ancestor directories, absolute)
/// created and owned the same. palm resolves destination and ownership from
/// the tree — a `home/` file under the user's home, a `root/` file at the
/// absolute path from `/` — so the interpreter places what it is handed and
/// decides nothing.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub src: String,
    pub dst: String,
    pub owner: String,
    pub group: String,
    /// Ancestor directories to create (absolute), owned like the file.
    /// Always present — empty when the destination sits at the tree root.
    #[serde(default)]
    pub dirs: Vec<String>,
}

/// A user on a host, declared by a `users/<name>` feature whose
/// `default.nix` carries `user = {…}`.
#[derive(Debug, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    /// Tree-relative subpath to the user's `default.nix` in the pinned feature
    /// tree (e.g. `features/users/dyl/default.nix`). compose imports the real
    /// file by subpath.
    pub module: Subpath,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Host {
    /// The system double the closure is built for, as declared. Always
    /// present — a declared host is buildable the moment it is named.
    pub system: System,
    /// The platform module the interpreter applies: palm's disk rule and
    /// boot contract on metal, the provider's image contract in the cloud.
    pub platform: Platform,
    /// The complete feature list: the cluster baseline followed by this
    /// host's declared features. The interpreter receives it verbatim.
    pub features: Vec<FeaturePath>,
    /// Users declared by this host's `users/<name>` features.
    pub users: Vec<User>,
    pub settings: serde_json::Map<String, serde_json::Value>,
    /// The host's endpoint id: the public half of its iroh key, derived from
    /// the seed at resolve. Always present — identity is a derived fact.
    pub endpoint: EndpointId,
    /// Every config module, in merge order (features in declared order), as a
    /// tree-relative subpath into the pinned feature tree (e.g.
    /// `features/security/default.nix`). compose imports the real `.nix`.
    pub modules: Vec<Subpath>,
    /// Files placed onto the host from the store: a feature's `home/` tree for
    /// each human user (owned by that user), and its `root/` tree at the
    /// absolute path from `/` (owned by root). Owner is the tree, never
    /// declared. Secrets are not here — a `.secret` is a deploy-time delivery,
    /// never a committed artifact nor part of the lock.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<File>,
}

impl Lock {
    /// Stable, diff-friendly rendering; the lock is committed and never hand
    /// edited. Nothing in Rust reads the lock back — palm authors it, Nix
    /// interprets it — so there is no parse-side schema check to keep in sync.
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self).context("serializing the lock")? + "\n")
    }
}
