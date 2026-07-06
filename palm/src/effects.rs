//! The impure edge of palm: file writes, git, and the subprocesses deploy
//! drives (nix, tofu). The other modules return plans; this one applies them.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use walkdir::WalkDir;

use crate::cloud;
use crate::identity::{self, Seed};
use crate::lock::{NarHash, Pin, StorePath};
use crate::resolve::Resolved;

/// Persist the resolved lock: write `clusters/<c>/cluster.lock`. Nix reads it
/// through a content-addressed store path palm hands the build, never git.
pub fn commit_lock(resolved: &Resolved) -> Result<()> {
    if !resolved.changed {
        return Ok(());
    }
    fs::write(&resolved.path, &resolved.rendered)
        .with_context(|| format!("writing {}", resolved.path.display()))
}

/// Write `clusters/<c>/cloud/main.tf.json`; no-op when the cluster declares
/// no cloud resources (no relay). Provider tokens come from the environment,
/// never the repo.
pub fn commit_cloud(resolved: &Resolved, root: &Path) -> Result<()> {
    let Some(rendered) = cloud::render_tofu(&resolved.manifest)? else {
        return Ok(());
    };
    let rel = format!("clusters/{}/cloud/main.tf.json", resolved.lock.cluster);
    let path = root.join(&rel);
    if fs::read_to_string(&path)
        .map(|old| old == rendered)
        .unwrap_or(false)
    {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(&path, rendered).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Apply cloud resources; called before host convergence. Unset
/// `DIGITALOCEAN_TOKEN` is tolerated — hosts deploy fine without it.
pub fn cloud_converge(resolved: &Resolved, root: &Path) -> Result<()> {
    let base = format!("clusters/{}/cloud", resolved.lock.cluster);
    let dir = root.join(&base);
    if !dir.join("main.tf.json").is_file() {
        return Ok(());
    }
    if std::env::var_os("DIGITALOCEAN_TOKEN").is_none() {
        println!("cloud: resources declared but DIGITALOCEAN_TOKEN is unset — not converged");
        return Ok(());
    }
    // tofu's working files: the provider lock is part of the declaration
    // (committed); the plugin dir is machine-local.
    let gitignore = dir.join(".gitignore");
    if !gitignore.is_file() {
        fs::write(&gitignore, ".terraform/\n")
            .with_context(|| format!("writing {}", gitignore.display()))?;
    }
    run_visible(
        Command::new("tofu")
            .current_dir(&dir)
            .args(["init", "-input=false"]),
        "tofu init",
    )?;
    run_visible(
        Command::new("tofu")
            .current_dir(&dir)
            .args(["apply", "-input=false", "-auto-approve"]),
        "tofu apply",
    )?;
    println!("cloud: converged");
    Ok(())
}

// ---------------------------------------------------------------------------
// Deploy subprocesses: stderr inherited throughout, stdout captured only
// where it carries a value.

/// Root `path` at `link`, so the collector cannot eat a closure a session
/// still holds open. The caller removes the link when the session ends.
pub fn gc_root(path: &Path, link: &Path) -> Result<()> {
    let _ = fs::remove_file(link);
    let status = Command::new("nix-store")
        .arg("--add-root")
        .arg(link)
        .arg("-r")
        .arg(path)
        .stdout(Stdio::null())
        .status()
        .context("running nix-store --add-root")?;
    if !status.success() {
        bail!("nix-store --add-root exited with {status}");
    }
    Ok(())
}

/// Build one attribute of a host's configuration via the data repo's flake.
/// Three content-addressed inputs reach Nix: the flake pair (staged alone, so
/// inputs resolve from flake.lock), the lock, and the re-materialised feature
/// tree — never the cluster dir, which carries tofu state, and never a
/// `.secret`.
pub fn nix_build(root: &Path, lock: &Path, host: &str, attr: &str) -> Result<PathBuf> {
    println!("building {host}.{attr}");
    let flake = store_add_flake(root)?;
    let lock_store = store_add_lock(lock)?;
    let tree = materialize_tree(root)?;
    // --impure: getFlake reads the staged flake, fetchTree accepts the
    // injected tree path only if it hashes to the pinned narHash.
    let expr = format!(
        "let p = builtins.getFlake \"path:{flake}\"; \
         lock = builtins.fromJSON (builtins.readFile \"{lock_store}/cluster.lock\"); \
         pinned = lock // {{ pin = lock.pin // {{ path = \"{tree}\"; }}; }}; \
         in (p.lib.composeLock pinned).\"{host}\".config.system.build.{attr}",
    );
    let out = Command::new("nix")
        .args([
            "build",
            "--no-link",
            "--print-out-paths",
            "--impure",
            // Bound the build: sized for an 11G VM, the smallest host that
            // builds today.
            "--max-jobs",
            "2",
            "--cores",
            "4",
            "--expr",
            &expr,
        ])
        .stderr(Stdio::inherit())
        .output()
        .context("running nix build")?;
    if !out.status.success() {
        bail!("nix build {host}.{attr} exited with {}", out.status);
    }
    let path = String::from_utf8(out.stdout).context("nix build output")?;
    Ok(PathBuf::from(path.trim()))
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

/// Hash the feature tree into a lock pin — no store path recorded, only the
/// NAR hash. `.secret` files are excluded: nothing secret rides the store.
/// compose re-materialises the tree at build and `fetchTree` verifies it.
pub fn pin_tree(root: &Path) -> Result<Pin> {
    let staged = stage_pinnable(root)?;
    let hash = NarHash::try_from(nar_hash(staged.path())?)?;
    Ok(Pin::of(hash))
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
            fs::copy(entry.path(), &to)
                .with_context(|| format!("copying {}", entry.path().display()))?;
        }
    }
    Ok(())
}

fn store_add(path: &Path, name: &str) -> Result<String> {
    let out = Command::new("nix")
        .args(["store", "add", "--name", name])
        .arg(path)
        .stderr(Stdio::inherit())
        .output()
        .context("running nix store add")?;
    if !out.status.success() {
        bail!("nix store add exited with {}", out.status);
    }
    Ok(String::from_utf8(out.stdout)
        .context("nix store add output")?
        .trim()
        .to_string())
}

fn nar_hash(path: &Path) -> Result<String> {
    let out = Command::new("nix")
        .args(["hash", "path"])
        .arg(path)
        .output()
        .context("running nix hash path")?;
    if !out.status.success() {
        bail!("nix hash path exited with {}", out.status);
    }
    Ok(String::from_utf8(out.stdout)
        .context("nix hash path output")?
        .trim()
        .to_string())
}

// The runtime feature delivers this path to irohd via systemd credentials.
const KEY_PATH: &str = "/var/lib/irohd/iroh.key";

/// The generation the local machine is running, by observation. `None` when
/// the question can't be answered (not a NixOS system).
pub fn current_generation() -> Option<PathBuf> {
    std::fs::read_link("/run/current-system").ok()
}

/// Deliver the host's iroh key to `KEY_PATH`, root-owned, outside the store.
pub fn deliver_key(seed: &Seed, cluster: &str, host: &str) -> Result<()> {
    pipe_into(
        escalate("install").args(["-D", "-m", "600", "/dev/stdin", KEY_PATH]),
        &identity::key_file(seed, cluster, host)?,
        "installing key file",
    )
}

/// palm runs as the operator and escalates; palmd is already root.
fn escalate(program: impl AsRef<std::ffi::OsStr>) -> Command {
    if unsafe { libc::geteuid() } == 0 {
        Command::new(program)
    } else {
        let mut cmd = Command::new("sudo");
        cmd.arg(program);
        cmd
    }
}

/// Ensure `path` is present in the local store, substituting when it isn't.
pub fn realise(path: &Path) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    run_visible(
        Command::new("nix-store").arg("--realise").arg(path),
        "realising the closure",
    )
}

/// Sets the system profile and switches into the new configuration.
pub fn activate(toplevel: &Path) -> Result<()> {
    run_visible(
        escalate("nix-env")
            .args(["--profile", "/nix/var/nix/profiles/system", "--set"])
            .arg(toplevel),
        "setting system profile",
    )?;
    run_visible(
        escalate(toplevel.join("bin/switch-to-configuration")).arg("switch"),
        "switch-to-configuration",
    )
}

/// Run a subprocess to completion with stdout/stderr inherited, bailing on a
/// nonzero exit.
pub fn run_visible(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} exited with {status}");
    }
    Ok(())
}

fn pipe_into(cmd: &mut Command, input: &str, what: &str) -> Result<()> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {what}"))?;
    child
        .stdin
        .take()
        .with_context(|| format!("{what}: no stdin"))?
        .write_all(input.as_bytes())
        .with_context(|| format!("{what}: writing stdin"))?;
    let status = child
        .wait()
        .with_context(|| format!("waiting for {what}"))?;
    if !status.success() {
        bail!("{what} exited with {status}");
    }
    Ok(())
}
