//! The store edge: the tree pin, the staging that computes it, and the one
//! build entry. The staged tree is the three roots exactly as a rev would
//! hold them — `.secret` files included, symlinks kept — so the pin agrees
//! with any tree `fetchTree` derives from a commit. Both invocations meet
//! here: `palm build` against the operator's working tree, the daemon's build
//! task against a fetched rev.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use protocol::lock::TreePin;
use walkdir::WalkDir;

use crate::proc;

/// The three root directories a tree pin covers, in placement order.
pub const ROOTS: [&str; 3] = ["features", "settings", "users"];

/// Hash the three roots into the lock's tree pin — the hash alone, never a
/// store path: a store path is machine-local and collectable, and the build
/// injects a fresh one it re-materialises.
pub fn pin_tree(repo: &Path) -> Result<TreePin> {
    let staged = stage_roots(repo)?;
    let out = proc::output(
        Command::new("nix")
            .args(["hash", "path"])
            .arg(staged.path()),
        "nix hash path",
    )?;
    Ok(TreePin::of(out.trim().to_string()))
}

/// The roots, staged alone: what the pin hashes and what the build adds to
/// the store — never the clusters, never the repo's own git state.
pub fn stage_roots(repo: &Path) -> Result<tempfile::TempDir> {
    let tmp = tempfile::tempdir().context("tempdir for the tree")?;
    for root in ROOTS {
        copy_tree(&repo.join(root), &tmp.path().join(root))?;
    }
    Ok(tmp)
}

/// Copy every file under `src` to `dst`, symlinks kept as symlinks — a NAR
/// distinguishes a link from its target, so a link copied as a file would
/// hash the staged tree away from every tree derived from a rev. `.secret`
/// files travel too: sealed bytes are part of the closure like any other file.
pub fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    if !src.exists() {
        return Ok(());
    }
    for entry in WalkDir::new(src).sort_by_file_name() {
        let entry = entry.with_context(|| format!("walking {}", src.display()))?;
        if entry.file_type().is_dir() {
            continue;
        }
        let to = dst.join(entry.path().strip_prefix(src).expect("walked under src"));
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        if entry.file_type().is_symlink() {
            let target = std::fs::read_link(entry.path())
                .with_context(|| format!("reading the link {}", entry.path().display()))?;
            std::os::unix::fs::symlink(&target, &to)
                .with_context(|| format!("linking {}", to.display()))?;
        } else {
            std::fs::copy(entry.path(), &to)
                .with_context(|| format!("copying {}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// Re-materialise the roots into the store for a build, verifying the store
/// add against `pin` — the same agreement `fetchTree` enforces, held before
/// any evaluation starts.
pub fn add_roots(repo: &Path, pin: &TreePin) -> Result<PathBuf> {
    let staged = stage_roots(repo)?;
    let hashed = proc::output(
        Command::new("nix")
            .args(["hash", "path"])
            .arg(staged.path()),
        "nix hash path",
    )?;
    if hashed.trim() != pin.nar_hash {
        bail!(
            "the working tree hashes to {}; the lock pins {} — run palm apply to \
             re-author the lock against this tree",
            hashed.trim(),
            pin.nar_hash
        );
    }
    let out = proc::output(
        Command::new("nix")
            .args(["store", "add", "--name", "source"])
            .arg(staged.path()),
        "nix store add",
    )?;
    Ok(PathBuf::from(out.trim()))
}

/// The belmont flake compose is evaluated from: pinned into palm at its own
/// build and rendered into a builder host's unit environment, so the Rust
/// that authored the lock and the Nix that reads it are the same revision.
/// The value is a flake URL; a bare path — the store path a release build
/// carries — gets the `path:` scheme it means.
///
/// A dev build falls back to the workspace as `git+file:`, so the source
/// filter is git's and the tree that reaches the store is the tree that is
/// committed. `path:` copies the directory whole, `target/` and all.
fn belmont_flake() -> String {
    let Some(flake) = option_env!("BELMONT_FLAKE")
        .map(str::to_owned)
        .or_else(|| std::env::var("BELMONT_FLAKE").ok())
    else {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("the builder crate sits at services/builder");
        return format!("git+file://{}", workspace.display());
    };
    if flake.starts_with('/') {
        format!("path:{flake}")
    } else {
        flake
    }
}

/// Where a build's out-link lands. `nix build --no-link` roots nothing, and a
/// builder host runs nix with `min-free` armed, so nix's own auto-GC may
/// collect a just-built closure in the window between the build and the
/// deploy that roots it. The link is the standard root: one per (host,
/// attribute), so the next build of the same one replaces it, which is how
/// the root is released.
const OUT_LINKS: &str = "/var/lib/belmont-builder/roots";

/// The out-link for one host's attribute, in a directory that exists. `palm
/// build` runs as the operator wherever they are, so a home the state
/// directory refuses falls back to a temporary one — the root still spans the
/// invocation that needs it.
fn out_link(host: &str, attr: &str) -> Result<PathBuf> {
    let mut dir = PathBuf::from(OUT_LINKS);
    if std::fs::create_dir_all(&dir).is_err() {
        dir = std::env::temp_dir().join("belmont-builder-roots");
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("making the build roots at {}", dir.display()))?;
    }
    Ok(dir.join(format!("{host}.{attr}")))
}

/// One host's composition: the pinned tree, the lock it reads, and the two
/// derived arguments that accompany it. Both invocations meet in this
/// type — `palm build` fills it from the seed, the build task from its
/// credential — so a closure is built through one entry whichever drives it.
pub struct Compose<'a> {
    /// The data repo whose three roots the tree pin covers.
    pub repo: &'a Path,
    /// The lock as it was rendered, verbatim.
    pub lock: &'a str,
    pub host: &'a str,
    /// Where the cluster's services are — derived, never stored.
    pub topology: &'a protocol::Topology,
    /// The builder hosts' public signing halves, in nix's
    /// `trusted-public-keys` form — derived the same way and stored the same
    /// nowhere.
    pub trusted: &'a [String],
    /// nix `--max-jobs` and `--cores`, the lock's declared knobs.
    pub jobs: u32,
    pub cores: u32,
}

impl Compose<'_> {
    /// Build one attribute of the host's system through `composeLock`, with
    /// the tree path re-materialised and verified against the lock's pin.
    pub fn build(&self, attr: &str) -> Result<PathBuf> {
        println!("building {}.{attr}", self.host);
        let lock: serde_json::Value =
            serde_json::from_str(self.lock).context("re-reading the rendered lock")?;
        let tree_path = {
            let pin = serde_json::from_value::<TreePin>(lock["tree"].clone())
                .context("the rendered lock's tree pin")?;
            add_roots(self.repo, &pin)?
        };
        let expr = format!(
            "let flake = builtins.getFlake \"{belmont}\"; \
             lock = builtins.fromJSON ''{lock}''; \
             pinned = lock // {{ tree = lock.tree // {{ path = \"{tree}\"; }}; }}; \
             topology = builtins.fromJSON ''{topology}''; \
             trusted = builtins.fromJSON ''{trusted}''; \
             in (flake.lib.composeLock {{ lock = pinned; inherit topology trusted; }})\
                .\"{host}\".config.system.build.{attr}",
            belmont = belmont_flake(),
            tree = tree_path.display(),
            topology = topology_json(self.topology)?,
            trusted = serde_json::to_string(self.trusted).context("rendering the trusted keys")?,
            host = self.host,
        );
        let link = out_link(self.host, attr)?;
        let out = proc::output(
            Command::new("nix")
                .args([
                    "build",
                    "--out-link",
                    &link.display().to_string(),
                    "--print-out-paths",
                    "--impure",
                    "--max-jobs",
                    &self.jobs.to_string(),
                    "--cores",
                    &self.cores.to_string(),
                    "--expr",
                ])
                .arg(&expr),
            "nix build",
        )?;
        Ok(PathBuf::from(out.trim()))
    }
}

/// The topology as compose's injected argument: endpoint ids as hex, which
/// is `EndpointId::to_string`'s own form and what the daemon's config parses.
fn topology_json(topology: &protocol::Topology) -> Result<String> {
    let hex = |ids: &[Vec<u8>]| -> Vec<String> { ids.iter().map(hex::encode).collect() };
    serde_json::to_string(&serde_json::json!({
        "log": hex(&topology.log),
        "object": hex(&topology.object),
    }))
    .context("rendering topology")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn copy_tree_keeps_links_and_secrets() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        write(src.path(), "features/a/default.nix", "{ }");
        write(src.path(), "features/a/root/etc/k.secret", "sealed");
        std::os::unix::fs::symlink("default.nix", src.path().join("features/a/link.nix")).unwrap();

        copy_tree(src.path(), dst.path()).unwrap();

        assert!(dst.path().join("features/a/root/etc/k.secret").exists());
        let link = dst.path().join("features/a/link.nix");
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    }
}
