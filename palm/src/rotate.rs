//! Seed rotation: everything the seed derives — identities, the secret
//! recipient — re-derives under the new one. Every `.secret` in the repo is
//! resealed and every cluster re-locked; delivery rides the ordinary deploy
//! that follows. A host palm cannot converge directly re-enrolls instead —
//! new identity keys never ride the log.

use std::path::Path;

use anyhow::{Context, Result};
use walkdir::WalkDir;

use crate::identity::Seed;
use crate::{deploy, resolve, secret};

/// Rotate the repo the cluster dir points at: reseal, then re-lock. The
/// caller commits and pushes; nothing here touches git or any machine.
pub fn run(old: &Seed, new: &Seed, cluster: &Path) -> Result<()> {
    let (root, _) = resolve::locate(cluster)?;

    let resealed = reseal(old, new, &root)?;
    println!("resealed {resealed} secrets to the new seed");

    let clusters = root.join("clusters");
    for entry in
        std::fs::read_dir(&clusters).with_context(|| format!("reading {}", clusters.display()))?
    {
        let dir = entry?.path();
        if dir.join("cluster.toml").is_file() {
            deploy::lock(new, &dir)?;
        }
    }
    println!("rotated — commit, `palm push`, then deploy each host with the new seed");
    Ok(())
}

/// Open every `.secret` under `root` with the old seed and seal it to the
/// new one, in place.
fn reseal(old: &Seed, new: &Seed, root: &Path) -> Result<usize> {
    let mut count = 0usize;
    for entry in WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| e.file_name() != ".git")
    {
        let entry = entry.with_context(|| format!("walking {}", root.display()))?;
        if !entry.file_type().is_file() || entry.path().extension().is_none_or(|x| x != "secret") {
            continue;
        }
        let sealed = std::fs::read(entry.path())
            .with_context(|| format!("reading {}", entry.path().display()))?;
        let plain = secret::open(old, &sealed)
            .with_context(|| format!("{} — sealed to the old seed?", entry.path().display()))?;
        std::fs::write(entry.path(), secret::seal(new, &plain)?)
            .with_context(|| format!("resealing {}", entry.path().display()))?;
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Seed;

    #[test]
    fn reseal_moves_custody_to_the_new_seed() -> Result<()> {
        let old = Seed::test_only([7u8; 32]);
        let new = Seed::test_only([9u8; 32]);
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("features/nix/root/etc");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("t.secret"), secret::seal(&old, b"hunter2")?)?;

        assert_eq!(reseal(&old, &new, tmp.path())?, 1);

        let sealed = std::fs::read(dir.join("t.secret"))?;
        assert_eq!(&*secret::open(&new, &sealed)?, b"hunter2");
        assert!(secret::open(&old, &sealed).is_err());
        Ok(())
    }
}
