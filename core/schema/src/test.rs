//! The one locket of the tests, [`Declaration::default`], and the names of its hosts and users.
//!
//! It has three hosts: `laptop`, a Mac at which `user` sits; `vm`, which runs Linux and builds; and
//! `cloud`, which runs the database and is the proxy. The app `site` runs on `cloud` at `example.org`.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Root, Seed};

use crate::declaration::{
    Builder, Built, Component, Declaration, Forward, Host, Platform, Signed, Storage, Tls, World,
};
use crate::interface::http::HANDLER as HTTP_HANDLER;
use crate::kernel::{self, State, Status};
use crate::nix::{BASE32, Derivation, PublicKey, SIGNER, StorePath};
use crate::{Caller, Hostname, Name, native};

/// The names of the hosts and the users, as text.
pub mod names {
    pub const LAPTOP: &str = "laptop";
    pub const VM: &str = "vm";
    pub const CLOUD: &str = "cloud";
    pub const USER: &str = "user";
    pub const OTHER_USER: &str = "other-user";
}

pub const LOCKET: Name = Name::from_static("test");

/// A Mac, which builds its own system.
pub const LAPTOP: Name = Name::from_static(names::LAPTOP);

/// The builder, which runs Linux.
pub const VM: Name = Name::from_static(names::VM);

/// The host of the database, and the proxy.
pub const CLOUD: Name = Name::from_static(names::CLOUD);

pub const SITE: Name = Name::from_static("site");

/// The forward of the relay, as `nix/modules/relay.nix` serves it.
pub const RELAYING: Forward = Forward {
    port: 7843,
    tls: Tls::Passthrough,
    proxy: false,
};

pub const HOSTNAME: Hostname = Hostname::from_static("example.org");

#[must_use]
pub fn root(seed: u64) -> Seed<Root> {
    let bytes = blake3::derive_key("locket 2026-12-08 test root seed", &seed.to_le_bytes());
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Seed::from_hex(&hex).expect("64 hex characters are a seed")
}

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

fn builder() -> Builder {
    let component = Name::from_static("builder");
    let seed = root(0).child(&LOCKET).child(&VM).component(&component);
    let name = format!("{LOCKET}-{VM}");
    Builder {
        host: VM,
        key: PublicKey::of(name, &seed.named_ed25519_key(SIGNER)),
    }
}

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

/// The locket at serial 1, without the components of the release, under the [`root`] of seed 0.
impl Default for Declaration {
    fn default() -> Declaration {
        let locket = root(0).child(&LOCKET);
        let host = |name: Name, platform: Platform, users: &[&str]| {
            let system = built(&format!("system-{name}-1"), platform);
            let seed = locket.child(&name);
            let host = Host {
                id: seed.id(),
                recipient: format!("recipient of {name}"),
                tokens: identity::jwk(&seed.p256_key()),
                platform,
                system: Some(system),
                boots: None,
                serve: BTreeMap::new(),
                users: users
                    .iter()
                    .map(|user| user.parse().expect("a user's name"))
                    .collect(),
            };
            (name, host)
        };
        let hosts = BTreeMap::from([
            host(CLOUD, Platform::Aarch64Linux, &[]),
            host(VM, Platform::Aarch64Linux, &[]),
            host(LAPTOP, Platform::Aarch64Darwin, &[names::USER]),
        ]);
        let every: Vec<Name> = hosts.keys().cloned().collect();
        let mut components = BTreeMap::new();
        let site = Component {
            world: World {
                imports: vec![crate::interface::http::TYPES],
                exports: vec![HTTP_HANDLER],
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
            recipient: format!("recipient of {LOCKET}"),
            serial: 1,
            hosts,
            database: CLOUD,
            storage: Storage {
                address: "file:///srv/locket".to_owned(),
                audience: None,
            },
            builder: builder(),
            proxy: Some(CLOUD),
            relay: None,
            resources: BTreeMap::new(),
            components,
            losing: BTreeSet::new(),
        }
    }
}

/// Returns the caller `user@laptop`.
#[must_use]
pub fn user() -> Caller {
    Caller::User {
        user: names::USER.parse().expect("a user's name"),
        host: LAPTOP,
    }
}

/// Returns the version of `component` in the tests' systems.
#[must_use]
pub fn version(component: &Name) -> StorePath {
    path(&format!("{component}.json"))
}

/// Returns the version of each component in the system of each host of `declaration`.
#[must_use]
pub fn versions(declaration: &Declaration) -> BTreeMap<Name, BTreeMap<Name, StorePath>> {
    let versions = |host: &Name| {
        let runs = declaration.runs(host).map(|(name, _)| name);
        let runs = runs.filter(|name| !native::is(name));
        runs.map(|name| (name.clone(), version(name))).collect()
    };
    let hosts = declaration.hosts.keys();
    hosts.map(|host| (host.clone(), versions(host))).collect()
}

/// Returns the status of `host` that runs each of its components.
#[must_use]
pub fn status(declaration: &Declaration, host: &Name) -> Status {
    Status {
        host: host.clone(),
        version: identity::VERSION.to_owned(),
        serial: Some(declaration.serial),
        digest: Some(Signed::draft(declaration, None, 0).envelope.digest),
        components: (declaration.runs(host))
            .map(|(name, _)| {
                let version = (!native::is(name)).then(|| version(name));
                let state = State::Running;
                (name.clone(), kernel::Component { version, state })
            })
            .collect(),
        addresses: BTreeSet::new(),
    }
}
