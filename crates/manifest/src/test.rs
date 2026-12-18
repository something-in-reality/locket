//! The canonical locket of [`schema::test`] as nix evaluates its `locket.nix`, for tests.

use std::collections::{BTreeMap, BTreeSet};

use schema::declaration::Platform;
use schema::test::{CLOUD, GUEST, HOSTNAME, LAPTOP, LOCKET, SITE};
use schema::{Hostname, Name};
use serde_json::json;

use crate::{App, Host, Locket, Machine, Role};

/// Returns the canonical locket: `laptop`, a Mac that builds its own system; `guest`, a Linux
/// machine that builds the Linux systems and the app; and `cloud`, a machine the stand-in Google
/// Cloud creates in the project `acme`, which creates buckets in `australia-southeast1`, with the
/// roles `database` and `edge`. The app `site`
/// runs on `cloud` at `example.org`, the stand-in Cloudflare's zone.
///
/// # Panics
///
/// Never panics: the accounts are each vendor's accounts.
#[must_use]
pub fn locket() -> Locket {
    let mut cloud = host(Platform::Aarch64Linux, [Role::Database, Role::Edge]);
    cloud.machine = Some(machine(json!({ "google-cloud": {
        "account": "acme", "zone": "australia-southeast1-b", "machine-type": "c4a-standard-1",
    }})));
    Locket {
        name: LOCKET,
        relay: None,
        bucket: None,
        hosts: BTreeMap::from([
            (LAPTOP, host(Platform::Aarch64Darwin, [Role::Builder])),
            (GUEST, host(Platform::Aarch64Linux, [Role::Builder])),
            (CLOUD, cloud),
        ]),
        apps: BTreeMap::from([(SITE, app([CLOUD], [HOSTNAME]))]),
        accounts: serde_json::from_value(json!({
            "cloudflare": { "example.org": {} },
            "google-cloud": { "acme": { "buckets": { "location": "australia-southeast1" } } },
        }))
        .expect("each vendor's accounts"),
    }
}

/// Returns a host of `platform` with `roles` and the module `base`, on a machine a person
/// installs, with no users.
///
/// # Panics
///
/// Never panics: `base` is a module's name.
#[must_use]
pub fn host(platform: Platform, roles: impl IntoIterator<Item = Role>) -> Host {
    Host {
        platform,
        machine: None,
        roles: roles.into_iter().collect::<BTreeSet<_>>(),
        builds: BTreeSet::from([platform]),
        modules: vec!["base".parse().expect("a module")],
        users: Vec::new(),
    }
}

/// Returns the machine that `options` configure, as nix prints `hosts.<host>.machine`:
/// `{ "<vendor>": { … } }` or `{ "hypervisor": { … } }`.
///
/// # Panics
///
/// Panics if `options` are neither one vendor's options with an `account` nor a guest's.
#[must_use]
pub fn machine(options: serde_json::Value) -> Machine {
    serde_json::from_value(options).expect("one vendor's options")
}

/// Returns an app on `hosts` that serves `hostnames`.
#[must_use]
pub fn app(
    hosts: impl IntoIterator<Item = Name>,
    hostnames: impl IntoIterator<Item = Hostname>,
) -> App {
    App {
        hosts: hosts.into_iter().collect(),
        hostnames: hostnames.into_iter().collect(),
    }
}
