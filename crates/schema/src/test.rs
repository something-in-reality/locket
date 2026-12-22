//! The canonical locket as values, for unit tests of pure logic.
//!
//! The canonical locket has three hosts: `laptop`, a Mac; `guest`, which runs Linux and is the builder;
//! and `cloud`, which runs the database and is the edge. The app `site` runs on `cloud` at
//! `example.org`; `manifest`'s `test::locket` is its file as nix evaluates it. [`declaration`] is
//! the declaration computed from it without the components of the release, under the root seed of
//! the simulation with seed 0. Its native components run on every host.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Format as _, Root, Seed};

use crate::declaration::{
    Builder, Built, Component, Declaration, Forward, Host, Instance, Platform, Signed, Source, Tls,
    World,
};
use crate::interface::http::HANDLER as HTTP_HANDLER;
use crate::kernel::{State, Status};
use crate::nix::{BASE32, Derivation, PublicKey, SIGNER, StorePath};
use crate::{Caller, Hostname, Name, native};

/// The canonical locket's name.
pub const LOCKET: Name = Name::from_static("test");

/// The Mac, which builds its own system.
pub const LAPTOP: Name = Name::from_static("laptop");

/// The builder, which runs Linux.
pub const GUEST: Name = Name::from_static("guest");

/// The host that runs the database, and the edge.
pub const CLOUD: Name = Name::from_static("cloud");

/// The app.
pub const SITE: Name = Name::from_static("site");

/// The forward of the relay's port on the host that serves it, as `nix/modules/relay.nix`
/// serves it: port 7843, passed through.
pub const RELAYING: Forward = Forward {
    port: 7843,
    tls: Tls::Passthrough,
    proxy: false,
};

/// The hostname that the app serves.
pub const HOSTNAME: Hostname = Hostname::from_static("example.org");

/// The memory of a component whose `component.toml` does not configure any: 64 MiB.
const MEMORY: u64 = 64 << 20;

/// Returns the root seed of the simulation with `seed`.
///
/// # Panics
///
/// Never panics: any 32 bytes are a valid seed.
#[must_use]
pub fn root(seed: u64) -> Seed<Root> {
    let bytes = blake3::derive_key("locket 2026-12-08 test root seed", &seed.to_le_bytes());
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Seed::from_hex(&hex).expect("64 hex characters are a seed")
}

/// Returns the store path of `name`: `/nix/store/<digest>-<name>`, where the digest is 32
/// characters of nix's base-32 alphabet derived from `name`.
///
/// # Panics
///
/// Panics if `name` is not the name of a store path.
#[must_use]
pub fn path(name: &str) -> StorePath {
    let digest: String = blake3::hash(name.as_bytes()).as_bytes()[..32]
        .iter()
        .map(|byte| char::from(BASE32[usize::from(byte % 32)]))
        .collect();
    format!("/nix/store/{digest}-{name}")
        .parse()
        .expect("a digest of nix's base-32 alphabet and a name are a store path")
}

/// Returns the builder of the canonical locket, with the key that its `builder` derives under the
/// root seed of the simulation with seed 0.
fn builder() -> Builder {
    let component = Name::from_static("builder");
    let seed = root(0).child(&LOCKET).child(&GUEST).component(&component);
    let name = format!("{LOCKET}-{GUEST}");
    Builder {
        host: GUEST,
        key: PublicKey::of(name, &seed.named_ed25519_key(SIGNER)),
    }
}

/// Returns the [`path`] of `name`, built by the derivation at the [`path`] of `{name}.drv` on
/// `platform`.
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

/// Returns the declaration of the canonical locket's files at serial 1, without the components
/// of the release, under the [`root`] of seed 0.
#[must_use]
pub fn declaration() -> Declaration {
    let locket = root(0).child(&LOCKET);
    let files = root(0).files_key();
    let host = |name: Name, platform: Platform| {
        let system = built(&format!("system-{name}-1"), platform);
        let seed = locket.child(&name);
        let host = Host {
            id: seed.id(),
            key: files.share(&seed).encode(),
            tokens: identity::jwk(&seed.p256_key()),
            platform,
            system: Some(system),
            machine: None,
            serve: BTreeMap::new(),
            records: BTreeMap::new(),
            egress: BTreeMap::new(),
            buckets: BTreeMap::new(),
            users: BTreeSet::new(),
            files: BTreeMap::new(),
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
        instance: Instance {
            source: Source::Store(built("site", Platform::Aarch64Linux)),
            world: World {
                imports: vec![crate::interface::http::TYPES],
                exports: vec![HTTP_HANDLER],
            },
            settings: BTreeMap::new(),
            memory: Some(MEMORY),
        },
        hosts: vec![CLOUD],
        hostnames: vec![HOSTNAME],
        sealed: BTreeMap::new(),
        topics: BTreeMap::new(),
    };
    components.insert(SITE, site);
    components.extend(native::components(&every, &CLOUD));
    Declaration {
        locket: LOCKET,
        serial: 1,
        hosts,
        database: CLOUD,
        builder: builder(),
        edge: Some(CLOUD),
        accounts: BTreeMap::new(),
        components,
    }
}

/// Returns the user `alice` of the laptop.
///
/// # Panics
///
/// Panics if `alice` is not a user's name, which it is.
#[must_use]
pub fn alice() -> Caller {
    Caller::User {
        user: "alice".parse().expect("a user's name"),
        host: LAPTOP,
    }
}

/// Returns the status of `host` running each component that `declaration` assigns to it.
#[must_use]
pub fn status(declaration: &Declaration, host: &Name) -> Status {
    let placed = declaration.components.iter();
    let placed = placed.filter(|(_, component)| component.runs_on(host));
    Status {
        host: host.clone(),
        version: identity::VERSION.to_owned(),
        serial: Some(declaration.serial),
        digest: Some(Signed::draft(declaration, None).envelope.digest),
        components: placed
            .map(|(name, _)| (name.clone(), State::Running))
            .collect(),
        addresses: BTreeSet::new(),
    }
}
