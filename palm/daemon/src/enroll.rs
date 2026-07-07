//! Enrollment, the installer side: read the medium the operator wrote, dial
//! the palm that minted it, prove the token, and become the host it names —
//! partition the sole free disk, import the closure, write the identity,
//! install, reboot.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use palm::enroll::{ALPN, Done, Hello, MEDIUM_FILE, MEDIUM_LABEL, Medium};
use palm::mesh::{Relay, dial, endpoint};
use tokio::io::{AsyncBufReadExt, BufReader};

pub async fn run() -> Result<()> {
    let medium = read_medium().await?;
    println!(
        "enrolling as `{}` of cluster `{}` — dialing {}",
        medium.host, medium.cluster, medium.palm
    );

    let relay = Relay::parse_opt(medium.relay.as_deref())?;
    let ep = endpoint(relay.as_ref(), Vec::new(), None).await?;
    let conn = dial(&ep, &medium.palm, &medium.addrs, relay.as_ref(), ALPN).await?;
    let (mut send, recv) = conn.open_bi().await.context("opening the enroll stream")?;

    let mut hello = serde_json::to_vec(&Hello {
        token: medium.token.clone(),
    })?;
    hello.push(b'\n');
    send.write_all(&hello).await.context("sending hello")?;

    // The verdict rides the same stream, success or not — palm is reading
    // exactly this one.
    let outcome = enact(recv).await;
    let verdict = match &outcome {
        Ok(()) => Done {
            ok: true,
            detail: "installed".into(),
        },
        Err(e) => Done {
            ok: false,
            detail: format!("{e:#}"),
        },
    };
    let mut line = serde_json::to_vec(&verdict)?;
    line.push(b'\n');
    send.write_all(&line).await.ok();
    send.finish().ok();
    match outcome {
        Ok(()) => {
            conn.closed().await;
            println!("enrolled — rebooting");
            reboot().await
        }
        // Exit nonzero: systemd restarts the unit and the installer dials again
        // with the same still-valid token.
        Err(e) => Err(e),
    }
}

/// Wait for the medium — a filesystem labeled `012-ENROLL` carrying
/// `enroll.toml` at its root — then read it.
async fn read_medium() -> Result<Medium> {
    let by_label = format!("/dev/disk/by-label/{MEDIUM_LABEL}");
    let mut waited = 0u64;
    while !Path::new(&by_label).exists() {
        if waited.is_multiple_of(30) {
            println!("waiting for the enroll medium (filesystem labeled {MEDIUM_LABEL})…");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        waited += 2;
    }
    std::fs::create_dir_all("/media/enroll").context("creating /media/enroll")?;
    let file = format!("/media/enroll/{MEDIUM_FILE}");
    // Already mounted when systemd restarts the unit after a failed attempt.
    if !Path::new(&file).exists() {
        sh("mount", &["-o", "ro", &by_label, "/media/enroll"]).await?;
    }
    let text = std::fs::read_to_string(&file)
        .with_context(|| format!("reading {MEDIUM_FILE} from the medium"))?;
    toml::from_str(&text).context("parsing the medium")
}

/// Become the offered host: partition, import the closure, write the
/// identity, install the bootloader.
async fn enact(recv: iroh::endpoint::RecvStream) -> Result<()> {
    let mut recv = BufReader::new(recv);
    let mut header = String::new();
    recv.read_line(&mut header)
        .await
        .context("reading the offer")?;
    let offer: palm::enroll::Offer = serde_json::from_str(&header).context("parsing the offer")?;
    println!(
        "offer: host `{}` of cluster `{}` ({})",
        offer.host, offer.cluster, offer.closure
    );

    release_mounts().await?;
    let disk = target_disk()?;
    println!("target disk: {disk}");
    partition(&disk).await?;
    bind_pool().await?;
    import(recv).await?;
    write_key(&offer.key)?;
    write_secrets(&offer.secrets)?;
    install(&offer.closure).await
}

/// A prior attempt may have left the target mounted — the verdict can outrun
/// the transport — so release /mnt before reading the disks as free or busy.
async fn release_mounts() -> Result<()> {
    if std::process::Command::new("findmnt")
        .args(["/mnt"])
        .stdout(Stdio::null())
        .status()
        .context("running findmnt")?
        .success()
    {
        sh("umount", &["-R", "/mnt"]).await?;
    }
    Ok(())
}

/// The sole disk not in use: every mounted device (the boot medium, the
/// enroll medium) is excluded; zero or several remainders refuse loudly —
/// a machine with disks to keep declares its target instead.
fn target_disk() -> Result<String> {
    let out = std::process::Command::new("lsblk")
        .args(["-J", "-o", "NAME,TYPE,RO,MOUNTPOINTS"])
        .output()
        .context("running lsblk")?;
    if !out.status.success() {
        bail!("lsblk exited with {}", out.status);
    }
    let tree: serde_json::Value = serde_json::from_slice(&out.stdout).context("parsing lsblk")?;

    fn in_use(dev: &serde_json::Value) -> bool {
        let mounted = dev["mountpoints"]
            .as_array()
            .is_some_and(|m| m.iter().any(|p| !p.is_null()));
        mounted
            || dev["children"]
                .as_array()
                .is_some_and(|c| c.iter().any(in_use))
    }

    let candidates: Vec<String> = tree["blockdevices"]
        .as_array()
        .context("lsblk shape")?
        .iter()
        .filter(|d| d["type"] == "disk" && d["ro"] == false && !in_use(d))
        .filter_map(|d| d["name"].as_str().map(|n| format!("/dev/{n}")))
        .collect();

    match candidates.as_slice() {
        [one] => Ok(one.clone()),
        [] => bail!("no free disk found — every disk is in use"),
        many => bail!(
            "several free disks ({}) — the recipe takes the sole free disk; \
             detach the extras or declare a target",
            many.join(", ")
        ),
    }
}

/// Run the baked disko script (destroy, format, mount at /mnt) against the
/// derived disk: the recipe was rendered with a sentinel device; substitute
/// the real one.
async fn partition(disk: &str) -> Result<()> {
    let script = std::env::var("DISKO_SCRIPT").context("DISKO_SCRIPT unset — not the image?")?;
    let text = std::fs::read_to_string(&script)
        .with_context(|| format!("reading disko script {script}"))?;
    let text = text.replace("/dev/012-enroll-target", disk);
    let run = PathBuf::from("/tmp/disko-run");
    std::fs::write(&run, text).context("writing the substituted disko script")?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755))
        .context("marking the disko script executable")?;
    sh("/tmp/disko-run", &[]).await
}

/// The pool's bind targets, exactly as the composed system mounts them:
/// /nix and /persist live on the pool; the store import must land there,
/// not on the tmpfs root.
async fn bind_pool() -> Result<()> {
    for dir in [
        "/mnt/pool/nix",
        "/mnt/pool/persist",
        "/mnt/nix",
        "/mnt/persist",
    ] {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {dir}"))?;
    }
    sh("mount", &["--bind", "/mnt/pool/nix", "/mnt/nix"]).await?;
    sh("mount", &["--bind", "/mnt/pool/persist", "/mnt/persist"]).await
}

/// Pipe the NAR export into the target store rooted at /mnt.
async fn import(mut nar: impl tokio::io::AsyncRead + Unpin) -> Result<()> {
    let mut child = tokio::process::Command::new("nix-store")
        .args(["--store", "local?root=/mnt", "--import"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("running nix-store --import")?;
    let mut stdin = child.stdin.take().context("import stdin")?;
    tokio::io::copy(&mut nar, &mut stdin)
        .await
        .context("piping the closure")?;
    drop(stdin);
    let status = child.wait().await.context("waiting for import")?;
    if !status.success() {
        bail!("nix-store --import exited with {status}");
    }
    Ok(())
}

fn write_key(key: &str) -> Result<()> {
    write_born("/var/lib/012-network/iroh.key", key.as_bytes()).context("the identity key")
}

/// The secrets the host is born with, at their persisted destinations.
fn write_secrets(secrets: &[palm::enroll::Born]) -> Result<()> {
    use base64::Engine;
    for s in secrets {
        let plain = base64::engine::general_purpose::STANDARD
            .decode(&s.data)
            .with_context(|| format!("decoding the secret for {}", s.dst))?;
        write_born(&s.dst, &plain).with_context(|| s.dst.clone())?;
        println!("born with {}", s.dst);
    }
    Ok(())
}

/// Root-owned, 0600, under the persist tree — where the composed system's
/// bind mounts will present it at `dst`.
fn write_born(dst: &str, content: &[u8]) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = format!("/mnt/persist{dst}");
    let dir = Path::new(&path)
        .parent()
        .with_context(|| format!("{dst} has no parent"))?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::write(&path, content).with_context(|| format!("writing {path}"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restricting {path}"))?;
    Ok(())
}

async fn install(closure: &str) -> Result<()> {
    sh(
        "nixos-install",
        &[
            "--root",
            "/mnt",
            "--system",
            closure,
            "--no-root-passwd",
            "--no-channel-copy",
        ],
    )
    .await
}

async fn reboot() -> Result<()> {
    sh("systemctl", &["reboot"]).await
}

async fn sh(program: &str, args: &[&str]) -> Result<()> {
    let status = tokio::process::Command::new(program)
        .args(args)
        .status()
        .await
        .with_context(|| format!("running {program}"))?;
    if !status.success() {
        bail!("{program} {} exited with {status}", args.join(" "));
    }
    Ok(())
}
