//! The impure edge of palm: file writes, git, and the subprocesses deploy
//! drives (nix, tofu). The other modules return plans; this one applies them.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use identity::{self, Seed};
use cluster::resolve::Resolved;

/// Persist the resolved lock: write `clusters/<c>/lock` and add it to the git
/// index, where pure flake evaluation reads from.
pub fn commit_lock(resolved: &Resolved) -> Result<()> {
    if !resolved.changed {
        return Ok(());
    }
    fs::write(&resolved.path, &resolved.rendered)
        .with_context(|| format!("writing {}", resolved.path.display()))?;
    git_add(
        &resolved.root,
        &format!("clusters/{}/lock", resolved.lock.cluster),
    )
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
    git_add(&resolved.root, &rel)?;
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
        git_add(&resolved.root, &format!("{base}/.gitignore"))?;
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
    for leaf in ["terraform.tfstate", ".terraform.lock.hcl"] {
        if dir.join(leaf).is_file() {
            git_add(&resolved.root, &format!("{base}/{leaf}"))?;
        }
    }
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
        git_add(&resolved.root, &format!("hosts/{host}/id.pub"))?;
        println!("minted identity for `{host}` → {}", path.display());
        minted = true;
    }
    Ok(minted)
}

fn git_add(root: &Path, rel: &str) -> Result<()> {
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["add", rel])
        .status()
        .with_context(|| format!("running git add {rel}"))?;
    if !status.success() {
        bail!("git add {rel} exited with {status}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Deploy effects. Every subprocess inherits stderr so long builds and
// installs stay visible; stdout is captured only where it carries a value.

/// Builds one attribute of a host's configuration against the live data
/// tree. Both repos are git worktrees, so plain paths give dirty-tree
/// flake semantics: tracked files, no commit required.
pub fn nix_build(flake: &Path, data: &Path, host: &str, attr: &str) -> Result<PathBuf> {
    let installable = format!(
        "{}#nixosConfigurations.{host}.config.system.build.{attr}",
        flake.display()
    );
    println!("building {installable}");
    let out = Command::new("nix")
        .args(["build", "--no-link", "--print-out-paths", &installable])
        .arg("--override-input")
        .arg("data")
        .arg(data)
        .stderr(Stdio::inherit())
        .output()
        .context("running nix build")?;
    if !out.status.success() {
        bail!("nix build {installable} exited with {}", out.status);
    }
    let path = String::from_utf8(out.stdout).context("nix build output")?;
    Ok(PathBuf::from(path.trim()))
}

/// Where deploy places the iroh key, root-owned outside the store; the runtime
/// feature hands it to palmd through systemd credentials.
const KEY_PATH: &str = "/var/lib/palmd/iroh.key";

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
