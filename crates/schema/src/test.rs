//! The canonical locket as values, for unit tests of pure logic.
//!
//! The canonical locket is `laptop`, a Mac that builds; `guest`, a Linux machine that builds; and
//! `cloud`, the host of the log and the objects and the edge; with the app `site` on `cloud` at
//! `example.org`. [`declaration`] is what its files declare with no component of the release,
//! under the root seed of the simulation of seed 0, as the crate `tests` pins.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Root, Seed};

use crate::declaration::{Built, Component, Declaration, Grants, Host, Platform, Source, World};
use crate::interface::HTTP_HANDLER;
use crate::kernel::{State, Status};
use crate::nix::{Derivation, StorePath};
use crate::{Hostname, Name, native};

/// The canonical locket's name.
pub const LOCKET: Name = Name::from_static("test");

/// The canonical locket's `locket.toml`, as a person writes it.
pub const FILE: &str = include_str!("test/locket.toml");

/// The Mac, a builder of its own platform.
pub const LAPTOP: Name = Name::from_static("laptop");

/// The Linux builder.
pub const GUEST: Name = Name::from_static("guest");

/// The host of the log and the objects, and the edge.
pub const CLOUD: Name = Name::from_static("cloud");

/// The app.
pub const SITE: Name = Name::from_static("site");

/// The hostname the app serves.
pub const HOSTNAME: Hostname = Hostname::from_static("example.org");

/// The memory a component whose `component.toml` states none holds: 64 MiB.
const MEMORY: u64 = 64 << 20;

/// Returns the root seed of the simulation of `seed`.
///
/// # Panics
///
/// Panics never: 32 bytes are a seed.
#[must_use]
pub fn root(seed: u64) -> Seed<Root> {
    let bytes = blake3::derive_key("locket 2026-12-08 test root seed", &seed.to_le_bytes());
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Seed::from_hex(&hex).expect("64 hex characters are a seed")
}

/// Returns the store path of `name`: `/nix/store/<digest>-<name>`, its digest 32 characters of
/// nix's base-32 alphabet that `name` derives.
#[must_use]
pub fn path(name: &str) -> StorePath {
    const ALPHABET: &[u8; 32] = b"0123456789abcdfghijklmnpqrsvwxyz";
    let digest: String = blake3::hash(name.as_bytes()).as_bytes()[..32]
        .iter()
        .map(|byte| char::from(ALPHABET[usize::from(byte % 32)]))
        .collect();
    StorePath(format!("/nix/store/{digest}-{name}"))
}

/// Returns [`path`] of `name`, made by the derivation [`path`] of `{name}.drv` on `platform`.
#[must_use]
pub fn built(name: &str, platform: Platform) -> Built {
    Built {
        path: path(name),
        derivation: Derivation {
            path: path(&format!("{name}.drv")),
            platform,
        },
    }
}

/// Returns what the canonical locket's files declare at serial 1 with no component of the
/// release, under [`root`] of seed 0.
#[must_use]
pub fn declaration() -> Declaration {
    let locket = root(0).child(&LOCKET);
    let host = |name: Name, platform: Platform| {
        let system = built(&format!("system-{name}-1"), platform);
        let host = Host {
            id: locket.child(&name).id(),
            platform,
            system: Some(system),
            machine: None,
            objects: None,
            hostnames: BTreeMap::new(),
        };
        (name, host)
    };
    let hosts = BTreeMap::from([
        host(CLOUD, Platform::Aarch64Linux),
        host(GUEST, Platform::Aarch64Linux),
        host(LAPTOP, Platform::Aarch64Darwin),
    ]);
    let every: Vec<Name> = hosts.keys().cloned().collect();
    let mut components = BTreeMap::new();
    let site = Component {
        source: Source::Store(built("site", Platform::Aarch64Linux)),
        world: World {
            imports: vec!["wasi:http/types@0.3.2".to_owned()],
            exports: vec![HTTP_HANDLER.to_owned()],
        },
        hosts: vec![CLOUD],
        hostnames: vec![HOSTNAME],
        settings: BTreeMap::new(),
        grants: Grants::default(),
        memory: MEMORY,
    };
    components.insert(SITE, site);
    for (name, world, grants) in native::components([]) {
        let native = Component {
            source: Source::Native,
            world,
            hosts: every.clone(),
            hostnames: Vec::new(),
            settings: BTreeMap::new(),
            grants,
            memory: 0,
        };
        components.insert(name, native);
    }
    Declaration {
        locket: LOCKET,
        serial: 1,
        hosts,
        logs: vec![CLOUD],
        objects: vec![CLOUD],
        builders: vec![GUEST, LAPTOP],
        edges: vec![CLOUD],
        components,
        topics: crate::retention().into_iter().collect(),
    }
}

/// Returns the status of `host` running each component `declaration` places on it.
#[must_use]
pub fn status(declaration: &Declaration, host: &Name) -> Status {
    let placed = declaration.components.iter();
    let placed = placed.filter(|(_, component)| component.runs_on(host.as_str()));
    Status {
        host: host.clone(),
        version: identity::VERSION.to_owned(),
        serial: Some(declaration.serial),
        components: placed
            .map(|(name, _)| (name.clone(), State::Running))
            .collect(),
        addresses: BTreeSet::new(),
    }
}
