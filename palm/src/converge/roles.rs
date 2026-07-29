//! The cluster-role table, one home: which host holds each role and the
//! service state that must survive there. resolve maps it into persist facts.

use crate::lock::manifest::{HostName, Manifest};

/// One cluster role. `state` paths under `/var/lib/private` belong to
/// DynamicUser services — systemd owns the `/var/lib/<name>` symlink into it,
/// so persisting the target keeps the scheme intact on a tmpfs root; postgres
/// is not DynamicUser, so its state sits at the plain path.
pub(crate) struct Role<'a> {
    pub host: Option<&'a HostName>,
    pub state: &'static [&'static str],
}

fn table<'a>(
    log: Option<&'a HostName>,
    database: Option<&'a HostName>,
    builder: Option<&'a HostName>,
) -> [Role<'a>; 3] {
    [
        Role {
            host: log,
            state: &["/var/lib/private/012-log"],
        },
        Role {
            host: database,
            state: &["/var/lib/postgresql"],
        },
        Role {
            host: builder,
            state: &[],
        },
    ]
}

/// The roles as the manifest declares them — resolve's view, before a lock exists.
pub(crate) fn of_manifest(manifest: &Manifest) -> [Role<'_>; 3] {
    table(
        manifest.cluster.log(),
        manifest.cluster.database(),
        manifest.cluster.builder(),
    )
}
