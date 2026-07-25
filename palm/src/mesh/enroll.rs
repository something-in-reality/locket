//! Enrollment: an enrolling host receives everything it *is* over one stream —
//! its identity key and closure #1 as a NAR export. A one-time token reaches
//! the installer on a medium — a FAT filesystem labeled `012-ENROLL` on
//! metal, the kernel cmdline of a kexec'd installer, the droplet's user_data
//! on a cloud member; the installer dials the palm that minted it and proves
//! the token. No console, no eyes; the seed never travels.

use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use zeroize::Zeroizing;

use crate::converge::{build, cloud, nix};
use crate::mesh::{Relay, endpoint_with_key};
use crate::seed::identity::{self, Seed};
use crate::seed::secret;

pub const ALPN: &[u8] = b"012/enroll/0";

/// The filesystem label the installer scans for; the medium file sits at its root.
pub const MEDIUM_LABEL: &str = "012-ENROLL";
pub const MEDIUM_FILE: &str = "enroll.toml";

/// What the operator carries to the installer: which palm to dial and the
/// one-time proof. Public, and only the token is single-use — it dies with
/// the session that minted it, so a stale medium authorizes nothing.
#[derive(Serialize, Deserialize)]
pub struct Medium {
    pub cluster: String,
    pub host: String,
    /// The enroll session's endpoint id — whom the installer dials.
    /// Seed-derived, stable per (cluster, host): a re-run answers an
    /// installer still dialing a killed session's id. Safe to pin — the id
    /// was always public (it rides this medium in the clear); the token
    /// alone gates enrolment.
    pub palm: String,
    pub token: String,
    /// The session's direct socket addresses — where the installer dials
    /// first. Enrollment needs no discovery: the medium says where.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addrs: Vec<std::net::SocketAddr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
}

/// The installer's first line: proof it holds the medium.
#[derive(Serialize, Deserialize)]
pub struct Hello {
    pub token: String,
}

/// What palm offers back, as one JSON line; the closure's NAR export stream
/// follows until the stream finishes.
#[derive(Serialize, Deserialize)]
pub struct Offer {
    pub cluster: String,
    pub host: String,
    /// The host's iroh secret, hex — becomes the persisted identity key.
    /// Zeroed on drop at both ends; it exists only on this E2E stream.
    pub key: Zeroizing<String>,
    /// The toplevel store path the NAR stream realises.
    pub closure: String,
    /// Every secret the host is born with — sealed-repo plaintexts (home
    /// trees included: uids are lock facts, known before the account exists)
    /// and derived credentials. A first boot is a complete one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<Delivered>,
}

/// One file the installer writes into the target, mode 0600.
#[derive(Serialize, Deserialize)]
pub struct Delivered {
    pub dst: String,
    /// The plaintext, base64 — it rides only this E2E stream, zeroed on drop.
    pub data: Zeroizing<String>,
    /// The owning uid; absent means root. The account doesn't exist yet —
    /// the uid is the lock's derived fact, so ownership lands at birth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
}

/// The installer's verdict, as one JSON line back.
#[derive(Serialize, Deserialize)]
pub struct Done {
    pub ok: bool,
    pub detail: String,
}

/// The enrolling operator session's QUIC socket, fixed so the firewall on
/// palm hosts can name it; every other session binds ephemeral.
pub const SESSION_PORT: u16 = 8013;

/// A session left open is a token left live; two hours outlasts any attended
/// enrollment and bounds the exposure of a forgotten one.
const SESSION_TTL: std::time::Duration = std::time::Duration::from_secs(2 * 3600);

/// Enroll `host`: build closure #1, mint the token onto a medium, deliver it
/// by the chosen carrier, then wait for the installer to dial and prove it.
/// One success ends the session.
pub fn run(
    seed: &Seed,
    cluster: &Path,
    host: &str,
    medium_out: Option<&Path>,
    kexec: Option<&str>,
) -> Result<()> {
    let (src, resolved) = build::source(seed, cluster)?;
    if !resolved.lock.hosts.contains_key(host) {
        bail!(
            "cluster `{}` declares no host `{host}`",
            resolved.lock.cluster
        );
    }
    if resolved.manifest.hosts[host].cloud.is_some() && medium_out.is_some() {
        bail!("--medium is the disk carrier's flag — `{host}`'s medium rides its droplet");
    }
    if resolved.manifest.hosts[host].cloud.is_some() && kexec.is_some() {
        bail!(
            "--kexec takes over a running Linux — `{host}` is cloud-declared; \
             kexec over the provider's stock image is a later leg"
        );
    }

    let toplevel = nix::build(
        &src.root,
        &resolved.path,
        host,
        "toplevel",
        resolved.lock.jobs(),
        resolved.lock.cores(),
    )?;
    // The session may hold this closure open across long installs and
    // retries; without a root the collector can eat it mid-stream.
    let root = std::env::temp_dir().join(format!("enroll-root-{host}"));
    nix::gc_root(&toplevel, &root)?;
    // The kexec bundle, built before the session opens so a broken build
    // fails here, not with a live token minted. Delivery consumes it at once.
    let bundle = kexec
        .map(|_| {
            nix::build_kexec(
                &src.root,
                resolved.lock.hosts[host].system.as_str(),
                resolved.lock.jobs(),
                resolved.lock.cores(),
            )
        })
        .transpose()?;
    let key = identity::key_file(seed, &resolved.lock.cluster, host)?;
    let session_key = identity::enroll_key(seed, &resolved.lock.cluster, host)?;
    let token = mint_token()?;
    // The lock spells the relay as a string; parse once for the endpoint, keep
    // the raw form as the medium's fallback when no home relay is observed.
    let relay_decl = resolved.lock.relay.clone();
    let relay = Relay::parse_opt(relay_decl.as_deref())?;

    let offer = Offer {
        cluster: resolved.lock.cluster.clone(),
        host: host.to_string(),
        key,
        closure: toplevel.display().to_string(),
        secrets: born_secrets(seed, &resolved, host)?,
    };

    tokio::runtime::Runtime::new()?.block_on(async {
        let ep = endpoint_with_key(
            session_key,
            relay.as_ref(),
            vec![ALPN.to_vec()],
            Some(SESSION_PORT),
        )
        .await?;

        // Dialable before the medium is written: the medium says where with
        // concrete facts — observed addresses and the observed home relay,
        // never a grammar word. Bounded, not gated: a LAN-only bench with no
        // internet must still mint a medium (direct addrs + mDNS carry it).
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), ep.online()).await;
        let addr = ep.addr();
        let medium = Medium {
            cluster: offer.cluster.clone(),
            host: host.to_string(),
            palm: ep.id().to_string(),
            token: token.clone(),
            addrs: addr.ip_addrs().copied().collect(),
            relay: addr
                .relay_urls()
                .next()
                .map(|u| u.to_string())
                .or(relay_decl),
        };
        // Three clearly distinct carriers, dispatched once on the declaration
        // and the flag; only the session (token, stream, verdict) is shared.
        let img_path = if resolved.manifest.hosts[host].cloud.is_some() {
            place_on_droplet(seed, &resolved, &src.local, host, &medium)?;
            None
        } else if let Some(dest) = kexec {
            place_by_kexec(
                dest,
                bundle.as_deref().expect("built with --kexec"),
                &medium,
            )?;
            None
        } else {
            Some(place_on_disk(&medium, medium_out, host)?)
        };

        let deadline = tokio::time::Instant::now() + SESSION_TTL;
        loop {
            let accepted = tokio::time::timeout_at(deadline, ep.accept()).await;
            let incoming = match accepted {
                Err(_) => {
                    if let Some(img) = &img_path {
                        let _ = std::fs::remove_file(img);
                    }
                    let _ = std::fs::remove_file(&root);
                    bail!("session expired — the token died unused; re-run enroll");
                }
                Ok(Some(incoming)) => incoming,
                Ok(None) => bail!("endpoint closed before any installer dialed"),
            };
            let conn = match incoming.await {
                Ok(conn) => conn,
                Err(e) => {
                    tracing::warn!(error = %e, "enroll accept failed");
                    continue;
                }
            };
            let (send, recv) = match conn.accept_bi().await {
                Ok(streams) => streams,
                Err(e) => {
                    tracing::warn!(error = %e, "enroll stream failed");
                    continue;
                }
            };
            let mut recv = BufReader::new(recv);
            let mut line = String::new();
            recv.read_line(&mut line).await.context("reading hello")?;
            let hello: Hello = match serde_json::from_str(&line) {
                Ok(hello) => hello,
                Err(e) => {
                    tracing::warn!(error = %e, "malformed hello — closing");
                    conn.close(1u32.into(), b"malformed hello");
                    continue;
                }
            };
            if hello.token != token {
                tracing::warn!("wrong token — closing");
                conn.close(1u32.into(), b"wrong token");
                continue;
            }
            println!("{host}: installer dialed in, token proven");
            match deliver(&offer, &toplevel, send, &mut recv).await {
                Ok(detail) => {
                    println!("{host}: enrolled — {detail}");
                    conn.close(0u32.into(), b"done");
                    ep.close().await;
                    if let Some(img) = &img_path {
                        let _ = std::fs::remove_file(img);
                    }
                    let _ = std::fs::remove_file(&root);
                    return Ok(());
                }
                Err(e) => {
                    println!("{host}: enrollment failed — {e:#}");
                    println!("{host}: still open — the installer retries");
                }
            }
        }
    })
}

/// Send the offer line, carry the closure as one NAR export, then read the
/// installer's verdict from the same stream.
async fn deliver(
    offer: &Offer,
    toplevel: &Path,
    mut send: iroh::endpoint::SendStream,
    recv: &mut BufReader<iroh::endpoint::RecvStream>,
) -> Result<String> {
    let mut header = Zeroizing::new(serde_json::to_vec(offer)?);
    header.push(b'\n');
    send.write_all(&header).await.context("sending the offer")?;

    // The closure as one NAR export: requisites first (-qR is topological),
    // so the installer imports in one pass.
    let paths = std::process::Command::new("nix-store")
        .args(["-qR"])
        .arg(toplevel)
        .output()
        .context("running nix-store -qR")?;
    if !paths.status.success() {
        bail!("nix-store -qR exited with {}", paths.status);
    }
    let mut export = tokio::process::Command::new("nix-store")
        .arg("--export")
        .args(String::from_utf8(paths.stdout)?.split_whitespace())
        .stdout(Stdio::piped())
        .spawn()
        .context("running nix-store --export")?;
    let mut nar = export.stdout.take().context("export stdout")?;
    println!("{}: streaming closure {}", offer.host, offer.closure);
    // A cut stream means the installer stopped reading to report — its verdict,
    // not the transport error, is the story then.
    let streamed = tokio::io::copy(&mut nar, &mut send).await;
    if streamed.is_ok() {
        let status = export.wait().await.context("waiting for export")?;
        if !status.success() {
            bail!("nix-store --export exited with {status}");
        }
        // EOF tells the installer the closure is whole; it installs, then speaks.
        send.finish().context("finishing the stream")?;
    }
    let verdict = read_verdict(recv).await;
    if verdict.is_err() {
        // No verdict AND a cut stream: the transport is the story.
        streamed.context("streaming the closure")?;
    }
    verdict
}

async fn read_verdict(recv: &mut BufReader<iroh::endpoint::RecvStream>) -> Result<String> {
    let mut verdict = String::new();
    recv.read_line(&mut verdict)
        .await
        .context("reading the verdict")?;
    let done: Done = serde_json::from_str(&verdict).context("the installer sent no verdict")?;
    if !done.ok {
        bail!("{}", done.detail);
    }
    Ok(done.detail)
}

/// What the host is born holding: every sealed secret's plaintext — home
/// trees owned by their lock-derived uids — and the derived credentials its
/// roles read.
fn born_secrets(
    seed: &Seed,
    resolved: &crate::lock::resolve::Resolved,
    host: &str,
) -> Result<Vec<Delivered>> {
    use base64::Engine;
    let b64 = &base64::engine::general_purpose::STANDARD;
    let entry = &resolved.lock.hosts[host];
    let humans: Vec<String> = entry
        .users
        .iter()
        .map(|u| u.name.clone())
        .filter(|n| n != "root")
        .collect();
    let uid_of = |owner: &str| {
        entry
            .users
            .iter()
            .find(|u| u.name == owner)
            .and_then(|u| u.uid)
    };
    let mut out = Vec::new();
    for (file, plain) in secret::born_payloads(seed, &resolved.root, &entry.features, &humans)? {
        out.push(Delivered {
            dst: file.dst,
            data: Zeroizing::new(b64.encode(plain.as_slice())),
            uid: match file.owner.as_str() {
                "root" => None,
                owner => uid_of(owner),
            },
        });
    }
    for (dst, content) in crate::converge::deliver::derived(seed, resolved, host)? {
        out.push(Delivered {
            dst,
            data: Zeroizing::new(b64.encode(content.as_bytes())),
            uid: None,
        });
    }
    Ok(out)
}

/// The disk carrier: mint the medium as a labeled image the operator
/// attaches to the installer; returns its path so success burns it.
fn place_on_disk(
    medium: &Medium,
    medium_out: Option<&Path>,
    host: &str,
) -> Result<std::path::PathBuf> {
    let img = medium_out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("enroll-{host}.img")));
    medium_image(medium, &img)?;
    println!("{host}: medium → {}", img.display());
    println!("{host}: attach the medium to the installer, boot the enroll image");
    println!("{host}: enrollment wipes the installer's fastest free disk");
    Ok(img)
}

/// The kexec carrier: copy the bundle's kernel and initrd to the running
/// Linux at `dest` and kexec it into the installer, the medium riding the
/// kernel cmdline. `dest` goes to ssh/scp verbatim — the operator's
/// ~/.ssh/config supplies ProxyJump and friends; palm knows no jump
/// vocabulary. No medium file is written: the token lives only on the
/// target's cmdline.
fn place_by_kexec(dest: &str, bundle: &Path, medium: &Medium) -> Result<()> {
    use base64::Engine;
    use std::process::Command;
    // The delivery escalates on the target; probe first so the failure names
    // the actual requirement instead of a hung prompt.
    if !Command::new("ssh")
        .args([dest, "sudo -n true"])
        .status()
        .context("running ssh")?
        .success()
    {
        bail!(
            "`sudo -n true` failed on {dest} — kexec delivery needs \
             passwordless sudo on the target"
        );
    }
    println!("copying the installer to {dest}:/tmp");
    crate::proc::run_visible(
        Command::new("scp")
            .arg(bundle.join("kernel"))
            .arg(bundle.join("initrd"))
            .arg(format!("{dest}:/tmp/")),
        "copying the installer",
    )?;
    let params =
        std::fs::read_to_string(bundle.join("cmdline")).context("reading the bundle's cmdline")?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(toml::to_string_pretty(medium)?);
    // base64 and store paths carry no quotes, so single quoting survives the
    // remote shell intact.
    let load = format!(
        "sudo kexec --load /tmp/kernel --initrd=/tmp/initrd \
         --command-line='{} enroll.medium={}'",
        params.trim(),
        b64
    );
    crate::proc::run_visible(
        Command::new("ssh").args([dest, load.as_str()]),
        "loading the installer for kexec",
    )?;
    println!("kexec loaded — booting {dest} into the installer");
    // The boot drops the connection, so a nonzero exit here is ambiguous;
    // try the orderly path, fall back to the raw exec, and let the session's
    // accept loop be the judge — a machine that never dials times the token out.
    if !Command::new("ssh")
        .args([dest, "sudo systemctl kexec"])
        .status()
        .context("running ssh")?
        .success()
    {
        let _ = Command::new("ssh").args([dest, "sudo kexec -e"]).status();
    }
    Ok(())
}

/// The cloud carrier: the machine and its medium arrive together — the
/// droplet is created (or replaced) with the medium as its user_data.
fn place_on_droplet(
    seed: &Seed,
    resolved: &crate::lock::resolve::Resolved,
    local: &Path,
    host: &str,
    medium: &Medium,
) -> Result<()> {
    cloud::commit(seed, resolved, local)?;
    cloud::provision(resolved, local, host, &toml::to_string_pretty(medium)?)?;
    println!("{host}: droplet provisioned — the medium rides its user_data");
    Ok(())
}

/// 32 random bytes, hex — single-use, never stored, dies with the session.
fn mint_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).context("gathering token entropy")?;
    Ok(hex::encode(bytes))
}

/// The medium as one ready artifact: a FAT volume labeled `012-ENROLL`
/// carrying `enroll.toml` — attachable to a VM, dd-able to a stick.
fn medium_image(medium: &Medium, img: &Path) -> Result<()> {
    let toml = toml::to_string_pretty(medium)?;
    let tmp = tempfile::tempdir().context("tempdir for the medium")?;
    let toml_path = tmp.path().join(MEDIUM_FILE);
    std::fs::write(&toml_path, toml).context("writing the medium file")?;

    let file = std::fs::File::create(img).with_context(|| format!("creating {}", img.display()))?;
    file.set_len(1 << 20).context("sizing the medium image")?;
    // The token is a bearer credential; the image doesn't get to be
    // world-readable for the session's lifetime.
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .context("restricting the medium image")?;
    drop(file);
    for (cmd, args) in [
        (
            "mkfs.vfat",
            vec![
                "-n".to_string(),
                MEDIUM_LABEL.to_string(),
                img.display().to_string(),
            ],
        ),
        (
            "mcopy",
            vec![
                "-i".to_string(),
                img.display().to_string(),
                toml_path.display().to_string(),
                format!("::{MEDIUM_FILE}"),
            ],
        ),
    ] {
        let out = std::process::Command::new(cmd)
            .args(&args)
            .output()
            .with_context(|| format!("running {cmd} — palm hosts carry dosfstools and mtools"))?;
        if !out.status.success() {
            bail!(
                "{cmd} exited with {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    Ok(())
}
