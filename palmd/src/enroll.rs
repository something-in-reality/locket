//! Enrollment, the newborn side: print an ephemeral endpoint id on the
//! console, accept exactly one offer, and become the host it names —
//! partition, import the closure, write the identity, install, reboot.

use std::process::Stdio;

use anyhow::{Context, Result, bail};
use palm::enroll::{ALPN, Done, Offer, endpoint};
use tokio::io::{AsyncBufReadExt, BufReader};
use tracing::warn;

pub async fn run(cluster: &str, relay: Option<&str>) -> Result<()> {
    let ep = endpoint(relay, vec![ALPN.to_vec()]).await?;
    // Console output: the id the operator carries to `palm enroll`.
    println!("cluster `{cluster}` — enrollment open");
    println!("endpoint {}", ep.id());
    println!(
        "run: palm enroll --cluster clusters/{cluster} --host <name> --endpoint {}",
        ep.id()
    );

    while let Some(incoming) = ep.accept().await {
        let connection = match incoming.await {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "enroll accept failed");
                continue;
            }
        };
        let (mut send, recv) = match connection.accept_bi().await {
            Ok(streams) => streams,
            Err(e) => {
                warn!(error = %e, "enroll stream failed");
                continue;
            }
        };
        // The verdict rides the same stream, success or not — the
        // seed-holder is reading exactly this one.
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
                connection.closed().await;
                println!("enrolled — rebooting");
                return reboot();
            }
            Err(e) => warn!(error = %e, "enrollment failed — still open"),
        }
    }
    Ok(())
}

/// Become the offered host: partition, import the closure, write the
/// identity, install the bootloader.
async fn enact(recv: iroh::endpoint::RecvStream) -> Result<()> {
    let mut recv = BufReader::new(recv);
    let mut header = String::new();
    recv.read_line(&mut header)
        .await
        .context("reading the offer")?;
    let offer: Offer = serde_json::from_str(&header).context("parsing the offer")?;
    println!(
        "offer: host `{}` of cluster `{}` → {} ({})",
        offer.host, offer.cluster, offer.disk, offer.closure
    );

    partition(&offer.disk)?;
    import(recv).await?;
    write_key(&offer.key)?;
    install(&offer.closure)
}

/// The metal contract, stamped: GPT partlabels ESP + root; the composed
/// system mounts by them (nix/metal.nix owns the other side).
fn partition(disk: &str) -> Result<()> {
    sh("sgdisk", &["--zap-all", disk])?;
    sh(
        "sgdisk",
        &[
            "-n",
            "1:0:+1G",
            "-t",
            "1:ef00",
            "-c",
            "1:disk-main-ESP",
            disk,
        ],
    )?;
    sh(
        "sgdisk",
        &[
            "-n",
            "2:0:0",
            "-t",
            "2:8300",
            "-c",
            "2:disk-main-root",
            disk,
        ],
    )?;
    sh("udevadm", &["settle"])?;
    sh("mkfs.vfat", &["/dev/disk/by-partlabel/disk-main-ESP"])?;
    sh(
        "mkfs.ext4",
        &["-F", "/dev/disk/by-partlabel/disk-main-root"],
    )?;
    std::fs::create_dir_all("/mnt").context("creating /mnt")?;
    sh("mount", &["/dev/disk/by-partlabel/disk-main-root", "/mnt"])?;
    std::fs::create_dir_all("/mnt/boot").context("creating /mnt/boot")?;
    sh(
        "mount",
        &["/dev/disk/by-partlabel/disk-main-ESP", "/mnt/boot"],
    )?;
    Ok(())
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
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all("/mnt/var/lib/irohd").context("creating /mnt/var/lib/irohd")?;
    let path = "/mnt/var/lib/irohd/iroh.key";
    std::fs::write(path, key).context("writing the identity key")?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .context("restricting the identity key")?;
    Ok(())
}

fn install(closure: &str) -> Result<()> {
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
}

fn reboot() -> Result<()> {
    sh("systemctl", &["reboot"])
}

fn sh(program: &str, args: &[&str]) -> Result<()> {
    let status = std::process::Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("running {program}"))?;
    if !status.success() {
        bail!("{program} {} exited with {status}", args.join(" "));
    }
    Ok(())
}
