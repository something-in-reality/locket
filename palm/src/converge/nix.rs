//! The store edge: build a host's closure from content-addressed inputs, pin
//! the feature tree, realise and root paths.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use walkdir::WalkDir;

use crate::lock::{NarHash, Pin, StorePath};
use crate::proc;

/// Build one attribute of a host's configuration via the data repo's flake.
/// Three content-addressed inputs reach Nix: the flake pair (staged alone, so
/// inputs resolve from flake.lock), the lock, and the re-materialised feature
/// tree — never the cluster dir, which carries tofu state, and never a
/// `.secret`.
pub fn build(
    root: &Path,
    lock: &Path,
    host: &str,
    attr: &str,
    jobs: u32,
    cores: u32,
) -> Result<PathBuf> {
    println!("building {host}.{attr}");
    let flake = store_add_flake(root)?;
    let lock_store = store_add_lock(lock)?;
    let tree = materialize_tree(root)?;
    let jobs = jobs.to_string();
    let cores = cores.to_string();
    // --impure: getFlake reads the staged flake, fetchTree accepts the
    // injected tree path only if it hashes to the pinned narHash.
    let expr = format!(
        "let p = builtins.getFlake \"path:{flake}\"; \
         lock = builtins.fromJSON (builtins.readFile \"{lock_store}/cluster.lock\"); \
         pinned = lock // {{ pin = lock.pin // {{ path = \"{tree}\"; }}; }}; \
         in (p.lib.composeLock pinned).\"{host}\".config.system.build.{attr}",
    );
    let out = proc::output(
        Command::new("nix").args([
            "build",
            "--no-link",
            "--print-out-paths",
            "--impure",
            // Both from the lock: --max-jobs (default 2 bounds rustc on the
            // smallest member), --cores (default 0 gives each job the machine).
            "--max-jobs",
            jobs.as_str(),
            "--cores",
            cores.as_str(),
            "--expr",
            &expr,
        ]),
        "nix build",
    )?;
    Ok(PathBuf::from(out.trim()))
}

/// A built image: the raw disk, and the toplevel its cmdline names —
/// the string palm finds the cmdline region by (`stamp`).
pub struct Image {
    pub raw: PathBuf,
    pub toplevel: PathBuf,
}

/// Build the disk image for `system` — generic per system: only the flake pair
/// reaches Nix, so no lock, tree or identity is baked in. `closure` is one
/// host's toplevel, shipped in the image's pool so a genesis machine converges
/// with no log to read it from.
pub fn build_image(
    root: &Path,
    system: &str,
    closure: Option<&Path>,
    jobs: u32,
    cores: u32,
) -> Result<Image> {
    println!("building the image for {system}");
    let flake = store_add_flake(root)?;
    let jobs = jobs.to_string();
    let cores = cores.to_string();
    let closure = closure.map_or_else(
        || "null".to_string(),
        |path| format!("\"{}\"", path.display()),
    );
    // Parenthesised: selection binds tighter than application, so the
    // toplevel's expression is this one with `.toplevel` on the outside.
    let image = format!(
        "let p = builtins.getFlake \"path:{flake}\"; \
         in (p.lib.image {{ for = \"{system}\"; closure = {closure}; }})",
    );
    let out = proc::output(
        Command::new("nix").args([
            "build",
            "--no-link",
            "--print-out-paths",
            "--impure",
            "--max-jobs",
            jobs.as_str(),
            "--cores",
            cores.as_str(),
            "--expr",
            &image,
        ]),
        "nix build",
    )?;
    let toplevel = proc::output(
        Command::new("nix").args([
            "eval",
            "--raw",
            "--impure",
            "--expr",
            &(image + ".toplevel"),
        ]),
        "nix eval",
    )?;
    Ok(Image {
        raw: crate::converge::stamp::raw(Path::new(out.trim()))?,
        toplevel: PathBuf::from(toplevel.trim()),
    })
}

/// Hash the feature tree into a lock pin — no store path recorded, only the
/// NAR hash. `.secret` files are excluded: nothing secret rides the store.
/// compose re-materialises the tree at build and `fetchTree` verifies it.
pub fn pin_tree(root: &Path) -> Result<Pin> {
    let staged = stage_pinnable(root)?;
    let out = proc::output(
        Command::new("nix")
            .args(["hash", "path"])
            .arg(staged.path()),
        "nix hash path",
    )?;
    Ok(Pin::of(NarHash::try_from(out.trim().to_string())?))
}

/// Sign a closure with the delivered signing key: provenance minted where
/// the bytes are made, riding the narinfo from here on.
pub fn sign(toplevel: &Path, key_file: &Path) -> Result<()> {
    proc::run(
        Command::new("nix")
            .args(["store", "sign", "--recursive", "--key-file"])
            .arg(key_file)
            .arg(toplevel),
        "signing the closure",
    )
}

/// Ensure `path` is present in the local store, substituting when it isn't.
pub fn realise(path: &Path) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    proc::run(
        Command::new("nix-store").arg("--realise").arg(path),
        "realising the closure",
    )
}

// Only the flake pair enters the store: evaluation sees the repo's declared
// inputs (belmont, nixpkgs) via flake.lock, never local state or secrets.
fn store_add_flake(root: &Path) -> Result<String> {
    let tmp = tempfile::tempdir().context("tempdir for the flake input")?;
    for f in ["flake.nix", "flake.lock"] {
        fs::copy(root.join(f), tmp.path().join(f)).with_context(|| {
            format!(
                "staging {f} from {} (a data repo is a flake; `nix flake lock` writes the pin)",
                root.display()
            )
        })?;
    }
    store_add(tmp.path(), "flake")
}

// Only the lock enters the store, never the cluster dir's tofu state.
fn store_add_lock(lock: &Path) -> Result<String> {
    let tmp = tempfile::tempdir().context("tempdir for the lock input")?;
    fs::copy(lock, tmp.path().join("cluster.lock"))
        .with_context(|| format!("staging lock {}", lock.display()))?;
    store_add(tmp.path(), "cluster")
}

fn materialize_tree(root: &Path) -> Result<StorePath> {
    let staged = stage_pinnable(root)?;
    StorePath::try_from(store_add(staged.path(), "features")?)
}

fn stage_pinnable(root: &Path) -> Result<tempfile::TempDir> {
    let tmp = tempfile::tempdir().context("tempdir for the feature tree")?;
    copy_pinnable(&root.join("features"), &tmp.path().join("features"))?;
    Ok(tmp)
}

fn copy_pinnable(src: &Path, dst: &Path) -> Result<()> {
    if !src.exists() {
        return Ok(());
    }
    for entry in WalkDir::new(src).sort_by_file_name() {
        let entry = entry.with_context(|| format!("walking {}", src.display()))?;
        let to = dst.join(
            entry
                .path()
                .strip_prefix(src)
                .expect("walkdir path under src"),
        );
        let is_secret = entry.path().extension().is_some_and(|x| x == "secret");
        // A directory exists only through its files — git's own semantics, so
        // the pin agrees with any tree derived from a rev.
        if !entry.file_type().is_dir() && !is_secret {
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            // The walk does not follow links; `fs::copy` does. Copying one
            // writes its target's bytes under its name, and git stores a link
            // — so the staged tree would hash differently from every tree
            // `fetchTree` derives from the rev, and every build would die
            // there.
            if entry.file_type().is_symlink() {
                let target = fs::read_link(entry.path())
                    .with_context(|| format!("reading the link {}", entry.path().display()))?;
                symlink(&target, &to).with_context(|| format!("linking {}", to.display()))?;
            } else {
                fs::copy(entry.path(), &to)
                    .with_context(|| format!("copying {}", entry.path().display()))?;
            }
        }
    }
    Ok(())
}

fn store_add(path: &Path, name: &str) -> Result<String> {
    let out = proc::output(
        Command::new("nix")
            .args(["store", "add", "--name", name])
            .arg(path),
        "nix store add",
    )?;
    Ok(out.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A NAR distinguishes a link from its target, so a staged link copied as
    /// a regular file hashes differently from the tree `fetchTree` derives
    /// from the rev — and the pin agrees with no tree at all. A link to a
    /// directory fails loudly; a link to a file diverges in silence.
    #[test]
    fn a_staged_link_is_still_a_link() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        fs::create_dir(src.path().join("dir")).unwrap();
        fs::write(src.path().join("dir/real"), b"bytes").unwrap();
        fs::write(src.path().join("dir/key.secret"), b"secret").unwrap();
        for (name, target) in [
            ("to-file", "dir/real"),
            ("to-dir", "dir"),
            ("to-nowhere", "dir/gone"),
            ("key.secret", "dir/key.secret"),
        ] {
            symlink(target, src.path().join(name)).unwrap();
        }

        let staged = dst.path().join("features");
        copy_pinnable(src.path(), &staged).unwrap();

        for (name, target) in [
            ("to-file", "dir/real"),
            ("to-dir", "dir"),
            ("to-nowhere", "dir/gone"),
        ] {
            let link = staged.join(name);
            assert!(
                link.symlink_metadata().unwrap().file_type().is_symlink(),
                "{name} was staged as a regular file"
            );
            assert_eq!(fs::read_link(&link).unwrap(), Path::new(target));
        }
        assert_eq!(fs::read(staged.join("dir/real")).unwrap(), b"bytes");
        // Nothing secret rides the store, by name — a link is no exception.
        assert!(staged.join("key.secret").symlink_metadata().is_err());
        assert!(!staged.join("dir/key.secret").exists());
    }
}
