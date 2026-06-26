//! The impure edge of palm: file writes, git, and the subprocesses deploy
//! drives (nix, tofu). The other modules return plans; this one applies them.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use walkdir::WalkDir;

use identity::{self, Seed};
use cluster::resolve::Resolved;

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

/// Mint `hosts/<h>/id.pub` for every host that lacks one. Returns whether any
/// were minted; the caller re-resolves the lock so it carries the new keys.
pub fn mint_identities(resolved: &Resolved, seed: &Seed) -> Result<bool> {
    let mut minted = false;
    for host in resolved.lock.hosts.keys() {
        let dir = resolved.root.join("hosts").join(host);
        let path = dir.join("id.pub");
        if path.exists() {
            continue;
        }
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        fs::write(&path, identity::id_pub(seed, host)?)
            .with_context(|| format!("writing {}", path.display()))?;
        println!("minted identity for `{host}` → {}", path.display());
        minted = true;
    }
    Ok(minted)
}

// ---------------------------------------------------------------------------
// Deploy effects. Every subprocess inherits stderr so long builds and
// installs stay visible; stdout is captured only where it carries a value.

/// Build one attribute of a host's configuration. The lock reaches Nix through
/// a content-addressed store path: palm ingests a minimal directory holding
/// only the lock (never the cluster dir, which carries tofu state) and points
/// the `data` input at it — nothing secret in the input.
/// compose reads the lock from `data` and the feature tree from the lock's pin.
pub fn nix_build(flake: &Path, lock: &Path, host: &str, attr: &str) -> Result<PathBuf> {
    let data = store_add_lock(lock)?;
    let installable = format!(
        "{}#nixosConfigurations.{host}.config.system.build.{attr}",
        flake.display()
    );
    println!("building {installable}");
    let out = Command::new("nix")
        .args(["build", "--no-link", "--print-out-paths", &installable])
        .arg("--override-input")
        .arg("data")
        .arg(format!("path:{data}"))
        .stderr(Stdio::inherit())
        .output()
        .context("running nix build")?;
    if !out.status.success() {
        bail!("nix build {installable} exited with {}", out.status);
    }
    let path = String::from_utf8(out.stdout).context("nix build output")?;
    Ok(PathBuf::from(path.trim()))
}

/// Ingest a minimal directory holding only the lock into the store, returning
/// its path — the `data` flake input. Only the lock enters the world-readable
/// store, never the cluster dir's tofu state.
fn store_add_lock(lock: &Path) -> Result<String> {
    let tmp = tempfile::tempdir().context("tempdir for the lock input")?;
    fs::copy(lock, tmp.path().join("lock"))
        .with_context(|| format!("staging lock {}", lock.display()))?;
    store_add(tmp.path(), "cluster")
}

/// Pin the feature tree: copy `features/` and `hosts/` into a tempdir (dropping
/// `.secret` files — nothing secret rides the world-readable store), ingest it
/// content-addressed, and return its store path and NAR hash as the lock's pin.
/// compose dereferences this with `builtins.fetchTree`. Reproducible: identical
/// content yields the identical pin, so re-running re-adds the same path.
pub fn pin_tree(root: &Path) -> Result<cluster::Pin> {
    let tmp = tempfile::tempdir().context("tempdir for the feature-tree pin")?;
    for sub in ["features", "hosts"] {
        copy_pinnable(&root.join(sub), &tmp.path().join(sub))?;
    }
    let path = store_add(tmp.path(), "features")?;
    let nar_hash = nar_hash(tmp.path())?;
    Ok(cluster::Pin::Path { path, nar_hash })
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
        let to = dst.join(entry.path().strip_prefix(src).expect("walkdir path under src"));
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
