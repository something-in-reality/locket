//! The canonical locket of [`schema::test`] as nix evaluates its files, for tests.

use std::collections::BTreeMap;

use schema::declaration::Platform;
use schema::test::{CLOUD, GUEST, HOSTNAME, LAPTOP, LOCKET, SITE};
use schema::{Hostname, Name};
use serde_json::json;

use crate::{App, Host, Locket, Machine};

/// Returns the canonical locket.
#[must_use]
pub fn locket() -> Locket {
    let mut cloud = host(Platform::Aarch64Linux);
    cloud.machine = Some(machine(json!({ "google-cloud": {
        "account": "acme", "zone": "us-central1-a", "machine-type": "c4a-standard-1",
    }})));
    Locket {
        name: LOCKET,
        relay: None,
        builder: Some(GUEST),
        database: Some(CLOUD),
        proxy: Some(CLOUD),
        hosts: BTreeMap::from([
            (LAPTOP, host(Platform::Aarch64Darwin)),
            (GUEST, host(Platform::Aarch64Linux)),
            (CLOUD, cloud),
        ]),
        apps: BTreeMap::from([(SITE, app(CLOUD, [HOSTNAME]))]),
        accounts: serde_json::from_value(json!({
            "cloudflare": { "example.org": {} },
            "google-cloud": { "acme": { "buckets": { "location": "us-central1" } } },
        }))
        .expect("each vendor's accounts"),
    }
}

/// Returns a host of `platform` with the module `base`, on a machine a person installs, with no
/// users.
#[must_use]
pub fn host(platform: Platform) -> Host {
    Host {
        platform,
        machine: None,
        modules: vec!["base".parse().expect("a module")],
        users: Vec::new(),
    }
}

/// Returns the machine that `options` configure, as nix prints `hosts.<host>.machine`.
#[must_use]
pub fn machine(options: serde_json::Value) -> Machine {
    serde_json::from_value(options).expect("one vendor's options")
}

/// Returns an app on `host` that serves `hostnames`.
#[must_use]
pub fn app(host: Name, hostnames: impl IntoIterator<Item = Hostname>) -> App {
    App {
        host,
        hostnames: hostnames.into_iter().collect(),
    }
}
