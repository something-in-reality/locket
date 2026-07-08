//! The cluster-role table, one home: which host holds each role, the service
//! state that must survive there, and the derived credential its services
//! read. resolve maps it into persist facts; deploy maps it into deliveries.

use anyhow::Result;
use zeroize::Zeroizing;

use crate::lock::Lock;
use crate::lock::manifest::{Builder, HostName, Manifest};
use crate::seed::identity::{self, Seed};

use super::cache;

/// One cluster role. `state` paths under `/var/lib/private` belong to
/// DynamicUser services — systemd owns the `/var/lib/<name>` symlink into it,
/// so persisting the target keeps the scheme intact on a tmpfs root; postgres
/// is not DynamicUser, so its state sits at the plain path.
pub(crate) struct Role<'a> {
    pub host: Option<&'a HostName>,
    pub state: &'static [&'static str],
    pub credential: Option<Credential>,
}

/// A derived credential: where it lands on the role's host, and its
/// derivation from the seed and cluster name.
pub(crate) struct Credential {
    pub dst: &'static str,
    pub derive: fn(&Seed, &str) -> Result<Zeroizing<String>>,
}

impl Role<'_> {
    pub(crate) fn holds(&self, host: &str) -> bool {
        self.host.map(HostName::as_str) == Some(host)
    }
}

/// The broker's env file: the server half of the same `log/root` leaf every
/// member reads as its token.
fn log_env(seed: &Seed, cluster: &str) -> Result<Zeroizing<String>> {
    Ok(Zeroizing::new(format!(
        "IGGY_ROOT_PASSWORD={}\n",
        identity::log_token(seed, cluster)?.trim()
    )))
}

fn table<'a>(
    log: Option<&'a HostName>,
    cache_host: Option<&'a HostName>,
    database: Option<&'a HostName>,
    builder: Option<&'a HostName>,
) -> [Role<'a>; 4] {
    [
        Role {
            host: log,
            state: &["/var/lib/private/012-log"],
            credential: Some(Credential {
                dst: "/var/lib/secrets/log-env",
                derive: log_env,
            }),
        },
        Role {
            host: cache_host,
            state: &["/var/lib/private/atticd"],
            credential: Some(Credential {
                dst: "/var/lib/secrets/attic-env",
                derive: cache::env_file,
            }),
        },
        Role {
            host: database,
            state: &["/var/lib/postgresql"],
            credential: None,
        },
        Role {
            host: builder,
            state: &[],
            credential: Some(Credential {
                dst: "/var/lib/secrets/attic-push.token",
                derive: cache::push_token,
            }),
        },
    ]
}

/// The roles as the manifest declares them — resolve's view, before a lock exists.
pub(crate) fn of_manifest(manifest: &Manifest) -> [Role<'_>; 4] {
    let cluster = &manifest.cluster;
    table(
        cluster.log.as_ref(),
        cluster.cache.as_ref(),
        cluster
            .app_services
            .as_ref()
            .and_then(|s| s.database.as_ref()),
        cluster.builder.as_ref().map(Builder::host),
    )
}

/// The roles as the lock records them — deploy's view.
pub(crate) fn of_lock(lock: &Lock) -> [Role<'_>; 4] {
    table(
        lock.log.as_ref(),
        lock.cache.as_ref().map(|c| &c.host),
        lock.database.as_ref(),
        lock.builder.as_ref().map(|b| &b.host),
    )
}
