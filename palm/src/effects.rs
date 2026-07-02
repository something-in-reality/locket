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

/// Persist the resolved lock: write `clusters/<c>/lock`. Nix reads it through a
/// content-addressed store path palm hands the build, never through git.
pub fn commit_lock(resolved: &Resolved) -> Result<()> {
    if !resolved.changed {
        return Ok(());
    }
    fs::write(&resolved.path, &resolved.rendered)
        .with_context(|| format!("writing {}", resolved.path.display()))
}

/// Render the cluster's cloud resources to `clusters/<c>/cloud/main.tf.json`
/// when any host declares a cloud existence — the cloud state lives inside the
/// cluster it belongs to. `tofu apply` interprets the artifact; provider tokens
/// come from the environment, never the repo.
pub fn commit_cloud(resolved: &Resolved) -> Result<()> {
    let Some(rendered) = cloud::render_tofu(&resolved.manifest)? else {
        return Ok(());
    };
    let rel = format!("clusters/{}/cloud/main.tf.json", resolved.lock.cluster);
    let path = resolved.root.join(&rel);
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
    println!("cloud resources rendered → {}", path.display());
    Ok(())
}

/// Cloud resources converge before machines do: apply the rendered
/// resources. An unset provider token reports and does nothing; hosts
/// deploy fine without a provider.
pub fn cloud_converge(resolved: &Resolved) -> Result<()> {
    let base = format!("clusters/{}/cloud", resolved.lock.cluster);
    let dir = resolved.root.join(&base);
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
// Deploy effects. Every subprocess inherits stderr so long builds and
// installs stay visible; stdout is captured only where it carries a value.

/// Build one attribute of a host's configuration. palm's flake exposes the
/// interpreter as a function — `lib.composeLock : lock -> nixosConfigurations`,
/// coupled to no cluster repo — and this applies it to *this* cluster's lock.
/// Two content-addressed inputs reach Nix, never the cluster dir (which carries
/// tofu state): the lock, ingested holding nothing but itself, and the freshly
/// re-materialised feature tree. palm injects the tree's store path into the
/// lock's pin, completing the `fetchTree` node compose dereferences — so the
/// build never depends on a store path the GC may have reclaimed.
pub fn nix_build(
    flake: &Path,
    root: &Path,
    lock: &Path,
    host: &str,
    attr: &str,
) -> Result<PathBuf> {
    let lock_store = store_add_lock(lock)?;
    let tree = materialize_tree(root)?;
    // Read the committed lock, inject the materialised tree path into its pin
    // (the lock itself holds only the hash), and apply the interpreter.
    // `--impure`: `getFlake` reads the working palm tree, `fetchTree` the
    // injected path — which it accepts only if it hashes to the pinned narHash.
    let expr = format!(
        "let p = builtins.getFlake \"path:{flake}\"; \
         lock = builtins.fromJSON (builtins.readFile \"{lock_store}/lock\"); \
         pinned = lock // {{ pin = lock.pin // {{ path = \"{tree}\"; }}; }}; \
         in (p.lib.composeLock pinned).\"{host}\".config.system.build.{attr}",
        flake = flake.display(),
    );
    println!("building {host}.config.system.build.{attr}");
    let out = Command::new("nix")
        .args([
            "build",
            "--no-link",
            "--print-out-paths",
            "--impure",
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

/// Ingest a minimal directory holding only the lock into the store, returning
/// its path; `nix_build` reads the lock back from there. Only the lock enters
/// the world-readable store, never the cluster dir's tofu state.
fn store_add_lock(lock: &Path) -> Result<String> {
    let tmp = tempfile::tempdir().context("tempdir for the lock input")?;
    fs::copy(lock, tmp.path().join("lock"))
        .with_context(|| format!("staging lock {}", lock.display()))?;
    store_add(tmp.path(), "cluster")
}

/// Pin the feature tree: stage `features/` (dropping `.secret` files —
/// nothing secret rides the world-readable store) and record the
/// recursive NAR hash of that content as the lock's pin. No store path is
/// recorded: identical content yields the identical hash, so palm
/// re-materialises the tree at build (`materialize_tree`) rather than commit a
/// store path the GC may later reclaim. compose verifies the materialised tree
/// against this hash with `builtins.fetchTree`.
pub fn pin_tree(root: &Path) -> Result<Pin> {
    let staged = stage_pinnable(root)?;
    let hash = NarHash::try_from(nar_hash(staged.path())?)?;
    Ok(Pin::of(hash))
}

/// Re-materialise the pinned feature tree into the store at build time and
/// return its content-addressed path. `pin_tree` committed only the hash, so no
/// store path is ever stranded by GC — this regenerates it from source on
/// demand. `nix_build` injects this path into the lock's pin; `fetchTree`
/// refuses it unless its NAR hash matches the lock's, so a source that drifted
/// since the lock fails the build loudly rather than building something stale.
fn materialize_tree(root: &Path) -> Result<StorePath> {
    let staged = stage_pinnable(root)?;
    StorePath::try_from(store_add(staged.path(), "features")?)
}

/// Stage the pinnable tree into a tempdir: copy `features/`, dropping
/// `.secret` files. The shared front of `pin_tree` (which hashes it) and
/// `materialize_tree` (which ingests it) — one definition of what the pin
/// covers.
fn stage_pinnable(root: &Path) -> Result<tempfile::TempDir> {
    let tmp = tempfile::tempdir().context("tempdir for the feature tree")?;
    copy_pinnable(&root.join("features"), &tmp.path().join("features"))?;
    Ok(tmp)
}

/// Copy `src` into `dst` excluding `.secret` files — nothing secret rides the
/// world-readable store. Structure and contents are preserved; mtimes are not,
/// and the NAR hash ignores them, so the pin stays stable across runs.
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
        if entry.file_type().is_dir() {
            fs::create_dir_all(&to).with_context(|| format!("creating {}", to.display()))?;
        } else if !is_secret {
            fs::copy(entry.path(), &to)
                .with_context(|| format!("copying {}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// `nix store add` a path content-addressed (recursive NAR, deterministic on
/// content), returning the resulting store path.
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

/// The recursive NAR hash of a path, SRI-encoded — exactly what `fetchTree`
/// verifies against the pin.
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

/// Where deploy places the iroh key, root-owned outside the store; the runtime
/// feature hands it to irohd through systemd credentials.
const KEY_PATH: &str = "/var/lib/irohd/iroh.key";

/// The generation the local machine is running, by observation. `None` when
/// the question can't be answered (not a NixOS system).
pub fn current_generation() -> Option<PathBuf> {
    std::fs::read_link("/run/current-system").ok()
}

/// Delivers the host's iroh identity key, root-owned, outside the store.
pub fn deliver_key(seed: &Seed, host: &str) -> Result<()> {
    install_keyfile(&identity::key_file(seed, host)?, KEY_PATH)
}

fn install_keyfile(body: &str, path: &str) -> Result<()> {
    pipe_into(
        Command::new("sudo").args(["install", "-D", "-m", "600", "/dev/stdin", path]),
        body,
        "installing key file",
    )
}

/// Sets the system profile and switches into the new configuration.
pub fn activate(toplevel: &Path) -> Result<()> {
    run_visible(
        Command::new("sudo")
            .args([
                "nix-env",
                "--profile",
                "/nix/var/nix/profiles/system",
                "--set",
            ])
            .arg(toplevel),
        "setting system profile",
    )?;
    run_visible(
        Command::new("sudo")
            .arg(toplevel.join("bin/switch-to-configuration"))
            .arg("switch"),
        "switch-to-configuration",
    )
}

/// Runs a subprocess to completion with stdout/stderr inherited — long
/// builds and installs stay visible — bailing on a nonzero exit. deploy is
/// the impure-edge runner shared by deploy's nix and tofu calls, rather
/// than keep a second copy of the same nine lines.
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
