//! The impure edge of palm: file writes, git, and the subprocesses deploy
//! drives (nix, ssh, nixos-anywhere). The other modules return plans; this
//! one applies them.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

/// Render the cluster's cloud resources to `cloud/main.tf.json` when any
/// host declares a cloud existence. `tofu apply` interprets the artifact;
/// provider tokens come from the environment, never the repo.
pub fn commit_cloud(generated: &Generated) -> Result<()> {
    let home = std::env::var_os("HOME").context("HOME is unset")?;
    let pubkey_path = Path::new(&home).join(".ssh/id_ed25519.pub");
    let pubkey = fs::read_to_string(&pubkey_path).unwrap_or_default();
    let Some(rendered) = palm_core::cloud::render_tofu(&generated.manifest, &pubkey)? else {
        return Ok(());
    };
    let path = generated.root.join("cloud/main.tf.json");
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
    git_add(generated, "cloud/main.tf.json")?;
    println!("cloud resources rendered → {}", path.display());
    Ok(())
}

/// Cloud resources converge before machines do: apply the rendered
/// resources, read each machine's address back. The result is host → ipv4
/// for every cloud-declared host — deploy's transport targets for
/// API-managed machines. An unset provider token reports and yields
/// nothing; members deploy fine without a provider.
pub fn cloud_converge(generated: &Generated) -> Result<BTreeMap<String, String>> {
    let dir = generated.root.join("cloud");
    if !dir.join("main.tf.json").is_file() {
        return Ok(BTreeMap::new());
    }
    if std::env::var_os("DIGITALOCEAN_TOKEN").is_none() {
        println!("cloud: resources declared but DIGITALOCEAN_TOKEN is unset — not converged");
        return Ok(BTreeMap::new());
    }
    // tofu's working files: the provider lock is part of the declaration
    // (committed); the plugin dir is machine-local.
    let gitignore = dir.join(".gitignore");
    if !gitignore.is_file() {
        fs::write(&gitignore, ".terraform/\n")
            .with_context(|| format!("writing {}", gitignore.display()))?;
        git_add(generated, "cloud/.gitignore")?;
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
    let out = Command::new("tofu")
        .current_dir(&dir)
        .args(["output", "-json"])
        .stderr(Stdio::inherit())
        .output()
        .context("running tofu output")?;
    if !out.status.success() {
        bail!("tofu output exited with {}", out.status);
    }
    let values: BTreeMap<String, serde_json::Value> =
        serde_json::from_slice(&out.stdout).context("decoding tofu output")?;
    let addrs: BTreeMap<String, String> = values
        .into_iter()
        .filter_map(|(host, v)| {
            let ip = v.get("value").and_then(|v| v.as_str())?;
            Some((host, ip.to_string()))
        })
        .collect();
    for rel in ["cloud/terraform.tfstate", "cloud/.terraform.lock.hcl"] {
        if generated.root.join(rel).is_file() {
            git_add(generated, rel)?;
        }
    }
    println!("cloud: converged — {} machine(s) addressed", addrs.len());
    Ok(addrs)
}

/// Mint `cache.pub` — the fleet's store-signing public key — when absent.
/// Returns true when minted; the caller re-plans so the world carries it.
pub fn mint_cache_key(generated: &Generated, seed: &Seed) -> Result<bool> {
    let path = generated.root.join("cache.pub");
    if path.exists() {
        return Ok(false);
    }
    let (_, public) = identity::nix_cache_key(seed)?;
    fs::write(&path, public).with_context(|| format!("writing {}", path.display()))?;
    git_add(generated, "cache.pub")?;
    println!("minted store-signing key → {}", path.display());
    Ok(true)
}

/// Mint `operator.pub` — the role's iroh public key — when absent, so the
/// relay's allowlist admits the dialing CLI. Returns true when minted.
pub fn mint_operator_id(generated: &Generated, seed: &Seed) -> Result<bool> {
    let path = generated.root.join("operator.pub");
    if path.exists() {
        return Ok(false);
    }
    fs::write(&path, identity::operator_id_pub(seed)?)
        .with_context(|| format!("writing {}", path.display()))?;
    git_add(generated, "operator.pub")?;
    println!("minted operator identity → {}", path.display());
    Ok(true)
}

/// Signs a closure with the fleet key so members accept it. The secret
/// key file is materialized beside the seed on first use.
pub fn sign_closure(seed: &Seed, store_path: &Path) -> Result<()> {
    let home = std::env::var_os("HOME").context("HOME is unset")?;
    let key_path = Path::new(&home).join(".config/012/nix-cache.key");
    if !key_path.exists() {
        let (secret, _) = identity::nix_cache_key(seed)?;
        let dir = key_path.parent().context("key path parent")?;
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        fs::write(&key_path, secret).with_context(|| format!("writing {}", key_path.display()))?;
        let mut perms = fs::metadata(&key_path)?.permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o600);
        fs::set_permissions(&key_path, perms)?;
    }
    run_visible(
        Command::new("nix")
            .args(["store", "sign", "--recursive", "--key-file"])
            .arg(&key_path)
            .arg(store_path),
        "signing closure",
    )
}

/// Seals a host's secrets: open each operator-sealed `.secret` source
/// with the seed-derived identity, reseal to the host's recipient,
/// commit the ciphertext under `hosts/<h>/sealed/`. age output is
/// randomized, so a source-hash manifest answers "is this blob
/// current?" — resealing happens only when a source changes.
pub fn seal_secrets(generated: &Generated, seed: &Seed, host: &str) -> Result<()> {
    use std::str::FromStr;
    let Some(world_host) = generated.world.hosts.get(host) else {
        return Ok(());
    };
    let entries: Vec<_> = world_host
        .sealed
        .values()
        .flatten()
        .chain(world_host.sealed_system.iter())
        .collect();
    if entries.is_empty() {
        return Ok(());
    }

    let manifest_rel = format!("hosts/{host}/sealed/.sources.toml");
    let manifest_path = generated.root.join(&manifest_rel);
    let mut hashes: BTreeMap<String, String> = fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|t| toml::from_str(&t).ok())
        .unwrap_or_default();

    let opener = age::x25519::Identity::from_str(&identity::operator_secrets_identity(seed)?)
        .map_err(|e| anyhow::anyhow!("operator age identity: {e}"))?;
    let recipient = age::x25519::Recipient::from_str(&identity::secrets_recipient(seed, host)?)
        .map_err(|e| anyhow::anyhow!("host age recipient: {e}"))?;

    let prefix = format!("hosts/{host}/sealed/");
    let mut resealed = false;
    for entry in &entries {
        let source_rel = entry
            .src
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix(".age"))
            .with_context(|| format!("unexpected sealed path {}", entry.src))?;
        let source_path = generated.root.join(source_rel);
        let mut source = fs::read(&source_path).with_context(|| format!("reading {source_rel}"))?;
        // The door: a plaintext `.secret` was just dropped in. Seal it to
        // the operator in place — deploy never leaves plaintext in the
        // tree.
        if !source.starts_with(b"age-encryption.org/v1") {
            let operator =
                age::x25519::Recipient::from_str(&identity::operator_secrets_recipient(seed)?)
                    .map_err(|e| anyhow::anyhow!("operator age recipient: {e}"))?;
            source = age_seal(&source, &operator)?;
            fs::write(&source_path, &source)
                .with_context(|| format!("sealing {source_rel} in place"))?;
            git_add(generated, source_rel)?;
            println!("sealed {source_rel} to the operator (plaintext replaced)");
        }
        let digest =
            data_encoding::HEXLOWER.encode(&<sha2::Sha256 as sha2::Digest>::digest(&source));
        let blob_path = generated.root.join(&entry.src);
        if blob_path.is_file() && hashes.get(source_rel) == Some(&digest) {
            continue;
        }
        let plain = age_open(&source, &opener).with_context(|| {
            format!("opening {source_rel} — sources must be sealed to the operator recipient")
        })?;
        let blob = age_seal(&plain, &recipient)?;
        if let Some(parent) = blob_path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        fs::write(&blob_path, blob).with_context(|| format!("writing {}", blob_path.display()))?;
        hashes.insert(source_rel.to_string(), digest);
        git_add(generated, &entry.src)?;
        resealed = true;
        println!("sealed {source_rel} → {}", entry.src);
    }
    // A secret that left its feature leaves no ciphertext behind.
    let expected: std::collections::BTreeSet<&str> =
        entries.iter().map(|e| e.src.as_str()).collect();
    let mut pruned = false;
    for blob in sealed_blobs(&generated.root.join(format!("hosts/{host}/sealed")))? {
        let rel = blob
            .strip_prefix(&generated.root)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !expected.contains(rel.as_str()) {
            fs::remove_file(&blob).with_context(|| format!("pruning {rel}"))?;
            git_add(generated, &rel)?;
            pruned = true;
            println!("pruned {rel} — its source left the tree");
        }
    }
    let sources: std::collections::BTreeSet<String> = expected
        .iter()
        .filter_map(|s| {
            s.strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(".age"))
                .map(String::from)
        })
        .collect();
    let before = hashes.len();
    hashes.retain(|k, _| sources.contains(k));
    if resealed || pruned || hashes.len() != before {
        let body = toml::to_string(&hashes).context("rendering source manifest")?;
        fs::write(&manifest_path, body)
            .with_context(|| format!("writing {}", manifest_path.display()))?;
        git_add(generated, &manifest_rel)?;
    }
    Ok(())
}

/// Every `.age` blob under a host's sealed dir.
fn sealed_blobs(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for entry in entries {
            let p = entry
                .with_context(|| format!("reading {}", d.display()))?
                .path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "age") {
                out.push(p);
            }
        }
    }
    Ok(out)
}

fn age_open(sealed: &[u8], identity: &age::x25519::Identity) -> Result<Vec<u8>> {
    let mut plain = Vec::new();
    std::io::Read::read_to_end(
        &mut age::Decryptor::new(sealed)
            .map_err(|e| anyhow::anyhow!("reading age header: {e}"))?
            .decrypt(std::iter::once(identity as &dyn age::Identity))
            .map_err(|e| anyhow::anyhow!("decrypting: {e}"))?,
        &mut plain,
    )
    .context("reading decrypted stream")?;
    Ok(plain)
}

fn age_seal(plain: &[u8], recipient: &age::x25519::Recipient) -> Result<Vec<u8>> {
    let mut sealed = Vec::new();
    let mut writer =
        age::Encryptor::with_recipients(std::iter::once(recipient as &dyn age::Recipient))
            .map_err(|e| anyhow::anyhow!("building encryptor: {e}"))?
            .wrap_output(&mut sealed)
            .map_err(|e| anyhow::anyhow!("starting encryption: {e}"))?;
    writer.write_all(plain).context("encrypting")?;
    writer
        .finish()
        .map_err(|e| anyhow::anyhow!("finishing encryption: {e}"))?;
    Ok(sealed)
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

// ---------------------------------------------------------------------------
// Deploy effects. Every subprocess inherits stderr so long builds and
// installs stay visible; stdout is captured only where it carries a value.

/// Deploy's transport policy, in one place. Rung (a) does not authenticate
/// hosts: a target's SSH key legitimately changes three times during a
/// bootstrap (vendor image → installer → installed system) — host identity
/// belongs to the mesh layer, where keys are derived, not observed. Calls
/// fail rather than prompt, so a detached deploy can never hang on a
/// question.
const SSH_OPTS: &[&str] = &[
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=10",
    "-o",
    "ServerAliveInterval=5",
    "-o",
    "ServerAliveCountMax=2",
    "-o",
    "StrictHostKeyChecking=no",
    "-o",
    "UserKnownHostsFile=/dev/null",
];

/// The deploy-wide jump host, read from the bootstrap sidecar once
/// before any remote hop.
static JUMP: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

pub fn set_jump(jump: Option<String>) {
    let _ = JUMP.set(jump);
}

fn jump() -> Option<&'static str> {
    JUMP.get().and_then(|j| j.as_deref())
}

/// The transport policy as argument material: SSH_OPTS plus the jump
/// when one is declared — except toward the jump host itself, which is
/// dialed directly (ssh refuses the loop).
fn ssh_opts(target: &str) -> Vec<String> {
    let mut opts: Vec<String> = SSH_OPTS.iter().map(|s| s.to_string()).collect();
    if let Some(j) = jump()
        && host_of(j) != host_of(target)
    {
        opts.push("-o".into());
        opts.push(format!("ProxyJump={j}"));
    }
    opts
}

/// The address behind an optional `user@`.
fn host_of(target: &str) -> &str {
    target.rsplit('@').next().unwrap_or(target)
}

fn ssh(target: &str) -> Command {
    let mut cmd = Command::new("ssh");
    cmd.args(ssh_opts(target)).arg(target);
    cmd
}

/// First contact: a fresh machine does not know the operator. When key
/// auth fails and `PALM_BOOTSTRAP_PASSWORD` is set, the operator's public
/// key is installed over password auth — afterwards every call is keyed.
/// The password never touches the repo; it lives one bootstrap long.
pub fn ensure_keyed(target: &str) -> Result<()> {
    // A machine seconds old may not have written its keys yet —
    // cloud-init installs them; auth is the one gate that cannot wait
    // behind itself. Patience, then the password path.
    let keyed = within(120, || {
        ssh(target)
            .arg("true")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    });
    if keyed {
        return Ok(());
    }
    let Some(password) = std::env::var_os("PALM_BOOTSTRAP_PASSWORD") else {
        bail!(
            "`{target}` rejects the operator key — set PALM_BOOTSTRAP_PASSWORD \
             to let deploy introduce itself on first contact"
        );
    };
    let home = std::env::var_os("HOME").context("HOME is unset")?;
    let pubkey_path = Path::new(&home).join(".ssh/id_ed25519.pub");
    let pubkey = fs::read_to_string(&pubkey_path)
        .with_context(|| format!("reading operator key {}", pubkey_path.display()))?;
    let script = format!(
        "mkdir -p ~/.ssh && printf '%s' '{}' >> ~/.ssh/authorized_keys",
        pubkey.trim_end().replace('\'', "'\\''") + "\n"
    );
    let status = Command::new("sshpass")
        .args(["-e", "ssh"])
        .args([
            "-o",
            "ConnectTimeout=10",
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "PreferredAuthentications=password",
        ])
        .arg(target)
        .arg(&script)
        .env("SSHPASS", &password)
        .status()
        .context("running sshpass (first contact)")?;
    if !status.success() {
        bail!("first-contact key install on `{target}` exited with {status}");
    }
    println!("operator key installed on `{target}`");
    Ok(())
}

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

/// A machine deploy can act on: the one palm runs on, or one behind SSH.
/// Every member operation — observing the running generation, delivering
/// the key, activating a configuration — is the same act on either; only
/// the transport differs, and it is named once here.
pub enum Machine<'a> {
    Local,
    Remote(&'a str),
}

impl Machine<'_> {
    /// The generation this machine is running, by observation. `None` when
    /// the question can't be answered (unreachable, or not a NixOS system).
    pub fn current_generation(&self) -> Option<PathBuf> {
        match self {
            Machine::Local => std::fs::read_link("/run/current-system").ok(),
            Machine::Remote(target) => {
                let out = ssh(target)
                    .arg("readlink /run/current-system")
                    .stderr(Stdio::null())
                    .output()
                    .ok()?;
                out.status
                    .success()
                    .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim().to_string()))
            }
        }
    }

    /// Makes a closure present: members receive it over the wire; the
    /// local store already holds what it built.
    pub fn receive(&self, store_path: &Path) -> Result<()> {
        match self {
            Machine::Local => Ok(()),
            // The push rides an authenticated channel from the machine
            // that built the closure; the receiving daemon's signature
            // gate exists for substituter pulls, and an adopted member's
            // old configuration trusts no fleet key yet.
            Machine::Remote(target) => run_visible(
                Command::new("nix")
                    .env("NIX_SSHOPTS", ssh_opts(target).join(" "))
                    .args([
                        "copy",
                        "--no-check-sigs",
                        "--to",
                        &format!("ssh-ng://{target}"),
                    ])
                    .arg(store_path),
                "nix copy",
            ),
        }
    }

    /// Delivers the host's protocol keys, root-owned, outside the store:
    /// the iroh identity and the age identity sealed secrets open with.
    pub fn deliver_key(&self, seed: &Seed, host: &str) -> Result<()> {
        self.install_keyfile(&identity::key_file(seed, host)?, KEY_PATH)?;
        self.install_keyfile(
            &identity::secrets_identity_file(seed, host)?,
            SECRETS_KEY_PATH,
        )
    }

    fn install_keyfile(&self, body: &str, path: &str) -> Result<()> {
        match self {
            Machine::Local => pipe_into(
                Command::new("sudo").args(["install", "-D", "-m", "600", "/dev/stdin", path]),
                body,
                "installing key file",
            ),
            Machine::Remote(target) => {
                let script = format!("umask 077 && mkdir -p /var/lib/hostd && cat > {path}");
                pipe_into(ssh(target).arg(&script), body, "delivering key file")
            }
        }
    }

    /// Sets the system profile and switches into the new configuration.
    pub fn activate(&self, toplevel: &Path) -> Result<()> {
        match self {
            Machine::Local => {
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
            Machine::Remote(target) => {
                let script = format!(
                    "nix-env --profile /nix/var/nix/profiles/system --set {p} && {p}/bin/switch-to-configuration switch",
                    p = toplevel.display()
                );
                run_visible(ssh(target).arg(&script), "remote activation")
            }
        }
    }
}

/// Where deploy places the key, root-owned; the runtime feature hands it
/// to hostd through systemd credentials.
const KEY_PATH: &str = "/var/lib/hostd/iroh.key";

/// The host's age identity; activation opens sealed secrets with it.
const SECRETS_KEY_PATH: &str = "/var/lib/hostd/secrets.key";

/// kexecs a fresh machine into the NixOS installer. The flake reference
/// satisfies argument validation; with machine substituters off, a
/// kexec-only run never evaluates it — fresh hosts have no buildable
/// configuration yet. Installer targets (ISO boots) are detected upstream
/// and left as-is.
pub fn kexec(flake: &Path, host: &str, target: &str) -> Result<()> {
    let mut cmd = Command::new("nixos-anywhere");
    cmd.args([
        "--phases",
        "kexec",
        "--no-use-machine-substituters",
        "--flake",
        &format!("{}#{host}", flake.display()),
        "--target-host",
        target,
    ]);
    if let Some(j) = jump()
        && host_of(j) != host_of(target)
    {
        cmd.args(["--ssh-option", &format!("ProxyJump={j}")]);
    }
    run_visible(&mut cmd, "nixos-anywhere kexec")
}

/// Polls a condition through a transient window — young machines drop
/// connections while they configure themselves; the machine's eventual
/// word beats the transport's mood.
fn within(secs: u64, mut check: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        if check() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

/// Polls a machine through its kexec transition: true once it answers
/// there, false if it never does within the budget.
pub fn await_installer(target: &str, secs: u64) -> bool {
    within(secs, || is_installer(target))
}

/// Polls a machine until it answers at all — a newborn's window covers
/// provider boot and first ssh.
pub fn await_ssh(target: &str, secs: u64) -> bool {
    within(secs, || {
        ssh(target)
            .arg("true")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

/// Whether the machine behind a target is running the NixOS installer —
/// observed, never assumed: a host whose hardware is on record may still
/// be waiting for its first install.
pub fn is_installer(target: &str) -> bool {
    ssh(target)
        .arg("grep -q VARIANT_ID=installer /etc/os-release")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Captures the hardware report from the installer into the data repo.
/// The ISO's `nixos` user reaches root through its passwordless sudo.
pub fn capture_facter(root: &Path, host: &str, target: &str) -> Result<()> {
    let facter = if target.starts_with("root@") {
        "nixos-facter"
    } else {
        "sudo -n nixos-facter"
    };
    let out = ssh(target)
        .arg(facter)
        .stderr(Stdio::inherit())
        .output()
        .context("running nixos-facter on the installer")?;
    if !out.status.success() {
        bail!("nixos-facter on {target} exited with {}", out.status);
    }
    let rel = format!("hosts/{host}/facter.json");
    let path = root.join(&rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    fs::write(&path, &out.stdout).with_context(|| format!("writing {}", path.display()))?;
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["add", &rel])
        .status()
        .with_context(|| format!("running git add {rel}"))?;
    if !status.success() {
        bail!("git add {rel} exited with {status}");
    }
    println!("hardware observed → {}", path.display());
    Ok(())
}

/// Installs a freshly built system onto a kexec'd machine: disko, install,
/// reboot, with the identity key delivered into the image.
pub fn install(seed: &Seed, host: &str, target: &str, disko: &Path, toplevel: &Path) -> Result<()> {
    let tree = tempdir(host)?;
    let key_dir = tree.join("var/lib/hostd");
    fs::create_dir_all(&key_dir).context("creating key tree")?;
    fs::write(key_dir.join("iroh.key"), identity::key_file(seed, host)?)
        .context("writing iroh key")?;
    fs::write(
        key_dir.join("secrets.key"),
        identity::secrets_identity_file(seed, host)?,
    )
    .context("writing secrets key")?;
    let mut cmd = Command::new("nixos-anywhere");
    cmd.args(["--phases", "disko,install"])
        .arg("--store-paths")
        .arg(disko)
        .arg(toplevel)
        .arg("--extra-files")
        .arg(&tree)
        .args(["--target-host", target]);
    if let Some(j) = jump()
        && host_of(j) != host_of(target)
    {
        cmd.args(["--ssh-option", &format!("ProxyJump={j}")]);
    }
    let result = run_visible(&mut cmd, "nixos-anywhere install");
    let _ = fs::remove_dir_all(&tree);
    result
}

/// The installed disk is interrogated before the machine resets: the boot
/// sector must carry GRUB and the BIOS boot partition must exist. The
/// reset is a sysrq hard reset — a kexec environment's soft reboot is the
/// one step this flow does not trust.
pub fn verify_install_and_reset(target: &str) -> Result<()> {
    let out = ssh(target)
        .arg(
            "dd if=/dev/vda bs=512 count=1 2>/dev/null | grep -ac GRUB; \
             fdisk -l /dev/vda | grep -c 'BIOS boot'",
        )
        .stderr(Stdio::inherit())
        .output()
        .context("interrogating the installed disk")?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let grub = lines.next().unwrap_or("0").trim() != "0";
    let ef02 = lines.next().unwrap_or("0").trim() != "0";
    if !(grub && ef02) {
        bail!(
            "installed disk failed verification (grub in boot sector: {grub}, \
             BIOS boot partition: {ef02}) — not resetting"
        );
    }
    println!("disk verified: boot sector carries GRUB, BIOS boot partition present");
    // The connection dies with the machine; any outcome is success.
    let _ = ssh(target)
        .arg("sync; sleep 1; echo b > /proc/sysrq-trigger")
        .status();
    Ok(())
}

fn tempdir(host: &str) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("palm-deploy-{host}-{}", std::process::id()));
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

fn run_visible(cmd: &mut Command, what: &str) -> Result<()> {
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

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::str::FromStr;

    use palm_core::identity::{Seed, secrets_identity_file, secrets_recipient};

    /// The derived encodings are real age material: what palm seals to a
    /// host's recipient, the host's delivered identity opens.
    #[test]
    fn derived_age_material_round_trips() {
        let seed = Seed::test_only([7u8; 32]);
        let recipient =
            age::x25519::Recipient::from_str(&secrets_recipient(&seed, "dev-vm").unwrap())
                .expect("recipient parses");
        let identity =
            age::x25519::Identity::from_str(secrets_identity_file(&seed, "dev-vm").unwrap().trim())
                .expect("identity parses");

        let mut sealed = Vec::new();
        let mut writer =
            age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
                .expect("encryptor")
                .wrap_output(&mut sealed)
                .expect("wrap");
        writer.write_all(b"dop_v1_example").expect("write");
        writer.finish().expect("finish");

        let mut opened = Vec::new();
        age::Decryptor::new(&sealed[..])
            .expect("decryptor")
            .decrypt(std::iter::once(&identity as &dyn age::Identity))
            .expect("decrypt")
            .read_to_end(&mut opened)
            .expect("read");
        assert_eq!(opened, b"dop_v1_example");
    }
}
