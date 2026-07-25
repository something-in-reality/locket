//! Enrollment, the installer side: read the medium, dial the palm that
//! minted it, prove the token, and become the host it names — import the
//! closure onto the target disk, write the identity, install, reboot. The
//! carrier is the image's word: an ISO reads a labeled disk, a kexec'd
//! installer reads its own kernel cmdline — both stamp the fastest free
//! disk; a cloud member reads its droplet's user_data and switches the disk
//! it booted from.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use palm::mesh::enroll::{ALPN, Done, Hello, MEDIUM_FILE, MEDIUM_LABEL, Medium};
use palm::mesh::{Relay, dial, endpoint};
use tokio::io::{AsyncBufReadExt, BufReader};

/// How the medium arrives — fixed by the image the daemon runs in, so the
/// enact story (stamp a free disk vs. switch the booted one) follows from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carrier {
    /// A FAT filesystem labeled `012-ENROLL` the operator attaches.
    Disk,
    /// The kernel cmdline: `enroll.medium=<base64>`, set by the palm that
    /// kexec'd this installer.
    Cmdline,
    /// The droplet's user_data, via the provider's cached metadata blob.
    Metadata,
}

impl FromStr for Carrier {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "disk" => Ok(Carrier::Disk),
            "cmdline" => Ok(Carrier::Cmdline),
            "metadata" => Ok(Carrier::Metadata),
            other => bail!("`{other}` is not an enroll carrier (disk|cmdline|metadata)"),
        }
    }
}

pub async fn run(carrier: Carrier) -> Result<()> {
    let medium = match carrier {
        Carrier::Disk => read_disk().await?,
        Carrier::Cmdline => read_cmdline()?,
        Carrier::Metadata => read_metadata().await?,
    };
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
    let outcome = enact(carrier, &conn, recv).await;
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
async fn read_disk() -> Result<Medium> {
    let by_label = format!("/dev/disk/by-label/{MEDIUM_LABEL}");
    let mut waited = 0u64;
    while !Path::new(&by_label).exists() {
        if waited.is_multiple_of(30) {
            println!("waiting for enroll medium: filesystem labeled {MEDIUM_LABEL}");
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

/// The kexec carrier delivered the medium with the boot itself: palm
/// appended it to the kernel cmdline it kexec'd this installer with.
fn read_cmdline() -> Result<Medium> {
    let cmdline = std::fs::read_to_string("/proc/cmdline").context("reading the kernel cmdline")?;
    medium_from_cmdline(&cmdline)
}

/// `enroll.medium=<base64>` on the cmdline, decoded to the same Medium toml
/// every other carrier delivers.
fn medium_from_cmdline(cmdline: &str) -> Result<Medium> {
    use base64::Engine;
    let b64 = cmdline
        .split_whitespace()
        .find_map(|word| word.strip_prefix("enroll.medium="))
        .context("no enroll.medium= on the kernel cmdline — not a kexec'd installer?")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .context("decoding enroll.medium")?;
    let text = std::str::from_utf8(&bytes).context("enroll.medium is not utf-8")?;
    toml::from_str(text).context("parsing the medium")
}

/// The provider's metadata blob, fetched from 169.254.169.254 and cached by
/// the member image's own metadata unit; `user_data` carries the medium
/// payload verbatim.
const METADATA: &str = "/run/do-metadata/v1.json";

/// Wait for the cached metadata blob, then read the medium from its
/// `user_data`. A droplet created before its enrollment carries none — keep
/// failing until enroll replaces the machine with a medium aboard.
async fn read_metadata() -> Result<Medium> {
    let mut waited = 0u64;
    while !Path::new(METADATA).exists() {
        if waited.is_multiple_of(30) {
            println!("waiting for enroll medium: {METADATA}");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        waited += 2;
    }
    let blob: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(METADATA).with_context(|| format!("reading {METADATA}"))?,
    )
    .context("parsing the metadata blob")?;
    let text = blob["user_data"]
        .as_str()
        .context("the metadata carries no user_data — enroll this host to deliver the medium")?;
    toml::from_str(text).context("parsing the medium")
}

/// Become the offered host, by the carrier's disk story: stamp the fastest
/// free disk (a RAM-resident installer), or switch the very disk the image
/// booted from (a cloud member).
async fn enact(
    carrier: Carrier,
    _conn: &iroh::endpoint::Connection,
    recv: iroh::endpoint::RecvStream,
) -> Result<()> {
    let mut recv = BufReader::new(recv);
    // The header carries the identity key and born secrets; it zeroes on drop.
    let mut header = zeroize::Zeroizing::new(String::new());
    recv.read_line(&mut header)
        .await
        .context("reading the offer")?;
    let offer: palm::mesh::enroll::Offer =
        serde_json::from_str(&header).context("parsing the offer")?;
    println!(
        "offer: host `{}` of cluster `{}` ({})",
        offer.host, offer.cluster, offer.closure
    );
    match carrier {
        Carrier::Disk | Carrier::Cmdline => enact_metal(&offer, recv).await,
        Carrier::Metadata => enact_cloud(&offer, recv).await,
    }
}

/// Partition, import the closure under /mnt, write the identity into the
/// persist tree, install the bootloader.
async fn enact_metal(
    offer: &palm::mesh::enroll::Offer,
    recv: BufReader<iroh::endpoint::RecvStream>,
) -> Result<()> {
    release_mounts().await?;
    let disk = target_disk()?;
    println!("target disk: {disk}");
    partition(&disk).await?;
    bind_pool().await?;
    import(recv, &["--store", "local?root=/mnt"]).await?;
    write_key("/mnt/persist", &offer.key)?;
    write_secrets("/mnt/persist", &offer.secrets)?;
    install(&offer.closure).await
}

/// The provider supplied the disk and the image's layout is final: import
/// into the live store, write the identity at its real paths, point the
/// system profile at the closure and stamp the next boot — `nixos-rebuild
/// boot`, spelled out. The reboot, not a live switch, ends this unit: the
/// member closure doesn't carry it, and a switch would kill the enrollment
/// mid-verdict.
async fn enact_cloud(
    offer: &palm::mesh::enroll::Offer,
    recv: BufReader<iroh::endpoint::RecvStream>,
) -> Result<()> {
    import(recv, &[]).await?;
    write_key("", &offer.key)?;
    write_secrets("", &offer.secrets)?;
    sh(
        "nix-env",
        &[
            "--profile",
            "/nix/var/nix/profiles/system",
            "--set",
            &offer.closure,
        ],
    )
    .await?;
    sh(
        &format!("{}/bin/switch-to-configuration", offer.closure),
        &["boot"],
    )
    .await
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

/// The pool takes the fastest free disk — nvme before everything else,
/// larger as tiebreak; other disks stay untouched; refuse only when no free
/// disk exists. Every mounted device (the boot medium, the enroll medium)
/// is in use, children included.
fn target_disk() -> Result<String> {
    // -b: SIZE in bytes, so the tiebreak compares numbers, not "477G".
    let out = std::process::Command::new("lsblk")
        .args(["-J", "-b", "-o", "NAME,TYPE,RO,SIZE,MOUNTPOINTS"])
        .output()
        .context("running lsblk")?;
    if !out.status.success() {
        bail!("lsblk exited with {}", out.status);
    }
    let tree: serde_json::Value = serde_json::from_slice(&out.stdout).context("parsing lsblk")?;
    pick_disk(&tree)
}

fn pick_disk(tree: &serde_json::Value) -> Result<String> {
    fn in_use(dev: &serde_json::Value) -> bool {
        let mounted = dev["mountpoints"]
            .as_array()
            .is_some_and(|m| m.iter().any(|p| !p.is_null()));
        mounted
            || dev["children"]
                .as_array()
                .is_some_and(|c| c.iter().any(in_use))
    }
    // Older lsblk spells -b sizes as strings; accept both.
    fn size(dev: &serde_json::Value) -> u64 {
        dev["size"]
            .as_u64()
            .or_else(|| dev["size"].as_str().and_then(|s| s.parse().ok()))
            .unwrap_or(0)
    }

    let mut free: Vec<(&str, u64)> = tree["blockdevices"]
        .as_array()
        .context("lsblk shape")?
        .iter()
        .filter(|d| d["type"] == "disk" && d["ro"] == false && !in_use(d))
        .filter_map(|d| d["name"].as_str().map(|n| (n, size(d))))
        .collect();
    free.sort_by_key(|(name, size)| (!name.starts_with("nvme"), std::cmp::Reverse(*size)));
    match free.first() {
        Some((name, _)) => Ok(format!("/dev/{name}")),
        None => bail!("no free disk found — every disk is in use"),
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

/// Pipe the NAR export into the store `store` names — the target rooted at
/// /mnt on metal, the live store on a cloud member.
async fn import(mut nar: impl tokio::io::AsyncRead + Unpin, store: &[&str]) -> Result<()> {
    let mut child = tokio::process::Command::new("nix-store")
        .args(store)
        .arg("--import")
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

fn write_key(root: &str, key: &str) -> Result<()> {
    write_born(root, "/var/lib/012-member/iroh.key", key.as_bytes()).context("the identity key")
}

/// The secrets the host is born with, at their persisted destinations.
fn write_secrets(root: &str, secrets: &[palm::mesh::enroll::Delivered]) -> Result<()> {
    use base64::Engine;
    for s in secrets {
        let plain = zeroize::Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(s.data.as_bytes())
                .with_context(|| format!("decoding the secret for {}", s.dst))?,
        );
        write_born_as(root, &s.dst, &plain, s.uid).with_context(|| s.dst.clone())?;
        println!("born with {}", s.dst);
    }
    Ok(())
}

/// Root-owned, 0600, under `root` — the persist tree the composed system
/// binds over `dst` on metal, `/` itself on a cloud member's stateful disk.
fn write_born(root: &str, dst: &str, content: &[u8]) -> Result<()> {
    write_born_as(root, dst, content, None)
}

/// The account behind `uid` doesn't exist yet — its uid is a lock fact, so
/// the file and every directory this write creates are owned at birth
/// (group `users`, the composed system's default for humans).
fn write_born_as(root: &str, dst: &str, content: &[u8], uid: Option<u32>) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    const USERS_GID: u32 = 100;
    let path = format!("{root}{dst}");
    let dir = Path::new(&path)
        .parent()
        .with_context(|| format!("{dst} has no parent"))?;
    let mut created = Vec::new();
    let mut probe = dir.to_path_buf();
    while !probe.exists() {
        created.push(probe.clone());
        match probe.parent() {
            Some(p) => probe = p.to_path_buf(),
            None => break,
        }
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    std::fs::write(&path, content).with_context(|| format!("writing {path}"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restricting {path}"))?;
    if let Some(uid) = uid {
        for dir in created.iter().rev() {
            std::os::unix::fs::chown(dir, Some(uid), Some(USERS_GID))
                .with_context(|| format!("owning {}", dir.display()))?;
        }
        std::os::unix::fs::chown(&path, Some(uid), Some(USERS_GID))
            .with_context(|| format!("owning {path}"))?;
    }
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

#[cfg(test)]
mod tests {
    use super::{Carrier, medium_from_cmdline, pick_disk};

    #[test]
    fn carrier_is_one_of_three_words() {
        assert_eq!("disk".parse::<Carrier>().unwrap(), Carrier::Disk);
        assert_eq!("cmdline".parse::<Carrier>().unwrap(), Carrier::Cmdline);
        assert_eq!("metadata".parse::<Carrier>().unwrap(), Carrier::Metadata);
        assert!("user-data".parse::<Carrier>().is_err());
        assert!("".parse::<Carrier>().is_err());
    }

    fn medium_b64() -> String {
        use base64::Engine;
        let toml = "cluster = \"dev\"\nhost = \"local-server\"\n\
                    palm = \"abc123\"\ntoken = \"deadbeef\"\n";
        base64::engine::general_purpose::STANDARD.encode(toml)
    }

    #[test]
    fn cmdline_carries_the_medium() {
        let cmdline = format!(
            "init=/nix/store/xxx/init loglevel=4 enroll.medium={} console=ttyS0\n",
            medium_b64()
        );
        let medium = medium_from_cmdline(&cmdline).unwrap();
        assert_eq!(medium.cluster, "dev");
        assert_eq!(medium.host, "local-server");
        assert_eq!(medium.palm, "abc123");
        assert_eq!(medium.token, "deadbeef");
    }

    #[test]
    fn cmdline_without_a_medium_refuses() {
        let err = medium_from_cmdline("init=/nix/store/xxx/init loglevel=4")
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("enroll.medium"), "{err}");
    }

    #[test]
    fn cmdline_with_malformed_base64_refuses() {
        let err = medium_from_cmdline("enroll.medium=not!!!base64")
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("decoding"), "{err}");
    }

    fn lsblk(devices: serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "blockdevices": devices })
    }

    fn disk(name: &str, size: u64) -> serde_json::Value {
        serde_json::json!({
            "name": name, "type": "disk", "ro": false, "size": size,
            "mountpoints": [null],
        })
    }

    #[test]
    fn nvme_beats_a_bigger_sata() {
        let tree = lsblk(serde_json::json!([
            disk("sda", 4_000_000_000_000u64),
            disk("nvme0n1", 500_000_000_000u64),
        ]));
        assert_eq!(pick_disk(&tree).unwrap(), "/dev/nvme0n1");
    }

    #[test]
    fn two_nvmes_take_the_larger() {
        let tree = lsblk(serde_json::json!([
            disk("nvme0n1", 500_000_000_000u64),
            disk("nvme1n1", 2_000_000_000_000u64),
        ]));
        assert_eq!(pick_disk(&tree).unwrap(), "/dev/nvme1n1");
    }

    #[test]
    fn a_single_free_disk_is_taken_as_before() {
        let tree = lsblk(serde_json::json!([
            disk("vda", 100_000_000_000u64),
            // The boot medium: mounted, so in use — never a candidate.
            {
                "name": "sr0", "type": "rom", "ro": true, "size": 1_000_000_000u64,
                "mountpoints": ["/iso"],
            },
        ]));
        assert_eq!(pick_disk(&tree).unwrap(), "/dev/vda");
    }

    #[test]
    fn no_free_disk_refuses() {
        let tree = lsblk(serde_json::json!([{
            "name": "sda", "type": "disk", "ro": false, "size": 1_000_000_000u64,
            "mountpoints": [null],
            "children": [{
                "name": "sda1", "type": "part", "ro": false, "size": 999_000_000u64,
                "mountpoints": ["/"],
            }],
        }]));
        let err = pick_disk(&tree).unwrap_err().to_string();
        assert!(err.contains("no free disk"), "{err}");
    }
}
