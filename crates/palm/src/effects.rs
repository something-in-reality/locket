//! The impure edge of palm: file writes, git, and (as they land)
//! subprocesses and the mesh. The other modules return plans; this one
//! applies them.

use std::fs;
use std::process::Command;

use anyhow::{Context, Result, bail};

use palm_core::identity::{self, Seed};
use palm_core::worldgen::Generated;

/// Persist the planned world: write world.json and add it to the git index,
/// where pure flake evaluation reads from.
pub fn commit_world(generated: &Generated) -> Result<()> {
    if !generated.changed {
        return Ok(());
    }
    fs::write(&generated.path, &generated.rendered)
        .with_context(|| format!("writing {}", generated.path.display()))?;
    let status = Command::new("git")
        .arg("-C")
        .arg(&generated.root)
        .args(["add", "world.json"])
        .status()
        .context("running git add world.json")?;
    if !status.success() {
        bail!("git add world.json exited with {status}");
    }
    Ok(())
}

/// Mint `hosts/<h>/id.pub` for every host that lacks one. Returns the number
/// of identities minted; the caller re-plans the world when that is nonzero.
pub fn mint_identities(generated: &Generated, seed: &Seed) -> Result<usize> {
    let mut minted = 0;
    for host in generated.world.hosts.keys() {
        let dir = generated.root.join("hosts").join(host);
        let path = dir.join("id.pub");
        if path.exists() {
            continue;
        }
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        fs::write(&path, identity::id_pub(seed, host)?)
            .with_context(|| format!("writing {}", path.display()))?;
        git_add(generated, &format!("hosts/{host}/id.pub"))?;
        println!("minted identity for `{host}` → {}", path.display());
        minted += 1;
    }
    Ok(minted)
}

fn git_add(generated: &Generated, rel: &str) -> Result<()> {
    let status = Command::new("git")
        .arg("-C")
        .arg(&generated.root)
        .args(["add", rel])
        .status()
        .with_context(|| format!("running git add {rel}"))?;
    if !status.success() {
        bail!("git add {rel} exited with {status}");
    }
    Ok(())
}
