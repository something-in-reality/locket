//! Per-host fact derivation: a manifest host into its resolved host.

use std::path::Path;

use anyhow::{Result, bail};

use crate::lock::manifest::{FeaturePath, ManifestHost};
use crate::lock::{Host, Persist, PersistKind, User};
use crate::seed::identity::{self, Seed};

use super::features::{enumerate_modules, place_files};

pub(super) fn resolve_host(
    seed: &Seed,
    root: &Path,
    cluster: &str,
    host: &str,
    decl: &ManifestHost,
    shared: &[FeaturePath],
    service_state: &[String],
) -> Result<Host> {
    // cluster features first, then this host's; palm injects no feature by name.
    let features: Vec<FeaturePath> = shared.iter().chain(decl.features.iter()).cloned().collect();

    let system = decl.system;
    let endpoint = identity::node_id(seed, cluster, host)?;

    let (modules, users) = enumerate_modules(root, &features)?;
    let files = place_files(root, &features, &users)?;

    let settings = match serde_json::to_value(&decl.settings)? {
        serde_json::Value::Object(map) => map,
        other => bail!("host `{host}`: settings serialized to {other:?}, expected an object"),
    };

    // A cloud member's disk is stateful — everything persists by construction,
    // and the pool recipe that consumes persist facts is not composed there.
    let persist = if decl.cloud.is_some() {
        Vec::new()
    } else {
        let declared: Vec<String> = decl.persist.iter().chain(service_state).cloned().collect();
        persist_set(host, &declared, &users, root, &features)?
    };

    Ok(Host {
        system,
        cloud: decl.cloud.clone(),
        persist,
        features,
        users,
        settings,
        endpoint,
        modules,
        files,
    })
}

/// What survives a reboot: the declared directories, then every delivered
/// secret's destination — derived, never declared, because a host that
/// forgets its secrets on reboot is broken by construction. Ownership is
/// derived too: a path under a declared user's home belongs to that user.
fn persist_set(
    host: &str,
    declared: &[String],
    users: &[User],
    root: &Path,
    features: &[FeaturePath],
) -> Result<Vec<Persist>> {
    let mut set = Vec::new();
    for path in declared {
        let (user, group, mode) = match path.strip_prefix("/home/") {
            Some(rest) => {
                let name = rest.split('/').next().unwrap_or_default();
                if !users.iter().any(|u| u.name == name) {
                    bail!(
                        "host `{host}`: persist path `{path}` names user `{name}`, \
                         which the host does not declare"
                    );
                }
                (name.to_string(), "users".to_string(), "0700".to_string())
            }
            None => ("root".to_string(), "root".to_string(), "0755".to_string()),
        };
        set.push(Persist {
            path: path.clone(),
            kind: PersistKind::Dir,
            user,
            group,
            mode,
        });
    }
    let humans: Vec<String> = users
        .iter()
        .map(|u| u.name.clone())
        .filter(|n| n != "root")
        .collect();
    for f in crate::seed::secret::placements(root, features, &humans)? {
        // A secret already inside a persisted directory rides that mount.
        if set
            .iter()
            .any(|p| f.dst.starts_with(&format!("{}/", p.path)))
        {
            continue;
        }
        set.push(Persist {
            path: f.dst,
            kind: PersistKind::File,
            user: f.owner,
            group: f.group,
            mode: "0600".to_string(),
        });
    }
    Ok(set)
}
