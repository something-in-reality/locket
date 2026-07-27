//! Per-host fact derivation: a manifest host into its resolved host.

use std::path::Path;

use anyhow::{Result, bail};

use crate::lock::manifest::{FeaturePath, ManifestHost, System};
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
    // shared features first, then this host's; palm injects no feature by name.
    let features: Vec<FeaturePath> = shared.iter().chain(decl.features.iter()).cloned().collect();

    let system = System::linux(decl.architecture);
    let endpoint = identity::node_id(seed, cluster, host)?;

    let (modules, users) = enumerate_modules(root, &features)?;
    // A feature naming no user places its `home/` tree in each of these.
    let humans: Vec<String> = users
        .iter()
        .map(|u| u.name.clone())
        .filter(|n| n != "root")
        .collect();
    let files = place_files(root, &features, &humans)?;

    let settings = match serde_json::to_value(&decl.settings)? {
        serde_json::Value::Object(map) => map,
        other => bail!("host `{host}`: settings serialized to {other:?}, expected an object"),
    };

    let declared: Vec<String> = decl.persist.iter().chain(service_state).cloned().collect();
    let persist = persist_set(host, &declared, &users, &humans, root, &features)?;

    Ok(Host {
        system,
        placement: decl.placement.clone(),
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
    humans: &[String],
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
    for f in super::features::secrets(root, features, humans)? {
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
