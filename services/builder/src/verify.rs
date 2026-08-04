//! Seedless verification of a fetched tree against its committed lock — the
//! part of `check`'s function that stands below the grammar. The lock
//! parses strictly (an unknown key refuses), it names the cluster the
//! credential names, and the tree it pins is the tree the rev holds —
//! re-derived, never trusted. The grammar half — that the lock is the one
//! its manifest re-authors — lives with the grammar in palm: `palm release`
//! holds it against every rev before a BUILD fact naming that rev can enter
//! the log, and `add_roots` re-checks the pin at the moment of build.

use std::path::Path;

use anyhow::{Context, Result, bail};
use protocol::Lock;

use crate::store;

/// The fetched rev's lock for `cluster`, verified: parsed strictly, named
/// correctly, and pinning exactly the tree beside it.
pub fn verify(repo: &Path, cluster: &str) -> Result<Lock> {
    let path = repo.join("clusters").join(cluster).join("cluster.lock");
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("reading {}; palm apply authors it", path.display()))?;
    let lock = Lock::parse(&text).with_context(|| path.display().to_string())?;
    if lock.cluster != cluster {
        bail!(
            "the lock at {} names cluster `{}`, not `{cluster}` — fetch a rev whose \
             lock palm apply authored for `{cluster}`",
            path.display(),
            lock.cluster
        );
    }
    let pin = store::pin_tree(repo)?;
    if pin.nar_hash != lock.tree.nar_hash {
        bail!(
            "the fetched tree hashes to {}; its lock pins {} — the rev is not one \
             palm apply authored, so push a rev it did",
            pin.nar_hash,
            lock.tree.nar_hash
        );
    }
    Ok(lock)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use protocol::Layout;
    use protocol::lock::{NixpkgsPin, Services};

    use super::*;

    fn write(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// A data repo shaped as a fetched rev would be: the three roots and a
    /// lock whose tree pin is authored from them.
    fn author(root: &Path, cluster: &str) {
        write(root, "features/dev/default.nix", "{ }\n");
        write(root, "users/dyl/default.nix", "{ }\n");
        let lock = Lock {
            cluster: cluster.into(),
            repo: "https://github.com/012-dev/fixture.git".into(),
            nixpkgs: NixpkgsPin::github(
                "nixos-unstable".into(),
                "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".into(),
                "sha256-Kell/SpJYVkHWMvnhqJz/8DqQg2b6PguxVWOuadbHCc=".into(),
            ),
            tree: store::pin_tree(root).unwrap(),
            layout: Layout::declared(),
            services: Services::default(),
            app_services: Default::default(),
            hosts: BTreeMap::new(),
        };
        write(
            root,
            &format!("clusters/{cluster}/cluster.lock"),
            &lock.to_json().unwrap(),
        );
    }

    #[test]
    fn a_fetched_rev_verifies_and_drift_refuses() {
        let repo = tempfile::tempdir().unwrap();
        author(repo.path(), "dev");

        let lock = verify(repo.path(), "dev").unwrap();
        assert_eq!(lock.cluster, "dev");

        // A cluster the rev never declared has no lock to read.
        let err = format!("{:#}", verify(repo.path(), "prod").unwrap_err());
        assert!(err.contains("reading"), "{err}");

        // A tree the pin does not cover appearing after authoring: refused.
        write(repo.path(), "features/dev/extra.nix", "{ }\n");
        let err = format!("{:#}", verify(repo.path(), "dev").unwrap_err());
        assert!(err.contains("pins"), "{err}");
    }

    #[test]
    fn a_lock_naming_another_cluster_is_refused_by_name() {
        let repo = tempfile::tempdir().unwrap();
        author(repo.path(), "dev");
        let text = std::fs::read_to_string(repo.path().join("clusters/dev/cluster.lock")).unwrap();
        write(
            repo.path(),
            "clusters/prod/cluster.lock",
            &text, // still says "dev" inside
        );
        let err = format!("{:#}", verify(repo.path(), "prod").unwrap_err());
        assert!(err.contains("names cluster `dev`"), "{err}");
    }
}
