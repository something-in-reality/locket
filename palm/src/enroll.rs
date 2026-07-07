//! Enrollment: an enrolling host receives everything it *is* over one stream —
//! its identity key and closure #1 as a NAR export. The operator carries a
//! one-time token to the installer on a medium (a FAT filesystem labeled
//! `012-ENROLL`); the installer dials the palm that minted it and proves the
//! token. No console, no eyes; the seed never travels.

use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, RelayMap, RelayMode, RelayUrl};
use serde::{Deserialize, Serialize};

/// Where the mesh homes: n0's public set, or the cluster's own relay. The
/// same shape irohd carries — parsed once at each edge from the `"default"`
/// -or-url string the lock and medium spell. palm and irohd share the shape,
/// never the code.
pub enum Relay {
    Default,
    Owned(RelayUrl),
}

impl Relay {
    /// Parse the relay as the lock and medium write it: `"default"` for n0's
    /// set, otherwise a relay url.
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "default" => Relay::Default,
            url => Relay::Owned(
                url.parse()
                    .with_context(|| format!("`{url}` is not a relay url"))?,
            ),
        })
    }

    /// Parse an optional relay string; `None` stays `None`.
    pub fn parse_opt(s: Option<&str>) -> Result<Option<Self>> {
        s.map(Relay::parse).transpose()
    }

    fn mode(relay: Option<&Relay>) -> RelayMode {
        match relay {
            Some(Relay::Default) => RelayMode::Default,
            Some(Relay::Owned(url)) => RelayMode::Custom(RelayMap::from(url.clone())),
            None => RelayMode::Disabled,
        }
    }

    /// Attach the relay to a dial address: the owned relay is one url; the
    /// default set is all of n0's, and iroh tries each — the peer homes on one.
    fn attach(&self, addr: EndpointAddr) -> EndpointAddr {
        match self {
            Relay::Owned(url) => addr.with_relay_url(url.clone()),
            Relay::Default => iroh::defaults::prod::default_relay_map()
                .urls::<Vec<_>>()
                .into_iter()
                .fold(addr, |addr, url| addr.with_relay_url(url)),
        }
    }
}
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::identity::{self, Seed};
use crate::{deploy, nix, secret};

pub const ALPN: &[u8] = b"012/enroll/0";

/// The filesystem label the installer scans for; the medium file sits at its root.
pub const MEDIUM_LABEL: &str = "012-ENROLL";
pub const MEDIUM_FILE: &str = "enroll.toml";

/// What the operator carries to the installer: which palm to dial and the
/// one-time proof. Public but single-use — it dies with the palm session
/// that minted it, so a stale medium authorizes nothing.
#[derive(Serialize, Deserialize)]
pub struct Medium {
    pub cluster: String,
    pub host: String,
    /// The minting palm session's endpoint id — whom the installer dials.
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
    pub key: String,
    /// The toplevel store path the NAR stream realises.
    pub closure: String,
    /// Root-owned secrets the host is born with — sealed-repo plaintexts and
    /// derived credentials, so a first boot is a complete one. Home secrets
    /// wait for the first deploy: their owners' uids don't exist at install.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<Born>,
}

/// One root-owned file the installer writes into the target, mode 0600.
#[derive(Serialize, Deserialize)]
pub struct Born {
    pub dst: String,
    /// The plaintext, base64 — it rides only this E2E stream.
    pub data: String,
}

/// The installer's verdict, as one JSON line back.
#[derive(Serialize, Deserialize)]
pub struct Done {
    pub ok: bool,
    pub detail: String,
}

/// The operator session's QUIC socket when it accepts (enrollment): fixed so
/// the firewall on palm hosts can name it. Dial-only sessions bind ephemeral.
pub const SESSION_PORT: u16 = 8013;

/// Bind an ephemeral endpoint: relay when the cluster has one, mDNS for the
/// same-LAN case. Both sides of enrollment bind this shape — palm accepts the
/// enroll ALPN on the fixed session port, the installer accepts nothing and
/// dials. Identity is the token, not the key, so no key is ever stored.
pub async fn endpoint(
    relay: Option<&Relay>,
    alpns: Vec<Vec<u8>>,
    port: Option<u16>,
) -> Result<Endpoint> {
    let builder = || -> Result<_> {
        let b = Endpoint::builder(presets::Minimal)
            .alpns(alpns.clone())
            .relay_mode(Relay::mode(relay));
        Ok(match port {
            Some(port) => b
                .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, port))
                .context("binding the session port")?,
            None => b,
        })
    };
    match builder()?
        .address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder())
        .bind()
        .await
    {
        Ok(endpoint) => Ok(endpoint),
        Err(e) => {
            tracing::warn!(error = %e, "mdns unavailable — continuing without local discovery");
            builder()?.bind().await.context("binding iroh endpoint")
        }
    }
}

/// Dial `id` at its known socket addresses, taking the relay along.
pub async fn dial(
    ep: &Endpoint,
    id: &str,
    addrs: &[std::net::SocketAddr],
    relay: Option<&Relay>,
    alpn: &[u8],
) -> Result<iroh::endpoint::Connection> {
    let id = id
        .parse()
        .with_context(|| format!("`{id}` is not an endpoint id"))?;
    let mut addr = EndpointAddr::new(id);
    for a in addrs {
        addr = addr.with_ip_addr(*a);
    }
    if let Some(relay) = relay {
        addr = relay.attach(addr);
    }
    ep.connect(addr, alpn)
        .await
        .context("dialing — is the peer on this network?")
}

/// Enroll `host`: build closure #1, mint the token onto a medium file, then
/// wait for the installer to dial and prove it. One success ends the session.
pub fn run(seed: &Seed, cluster: &Path, host: &str, medium_out: Option<&Path>) -> Result<()> {
    let (src, resolved) = deploy::source(seed, cluster)?;
    if !resolved.lock.hosts.contains_key(host) {
        bail!(
            "cluster `{}` declares no host `{host}`",
            resolved.lock.cluster
        );
    }

    let toplevel = nix::build(&src.root, &resolved.path, host, "toplevel")?;
    // The session may hold this closure open across long installs and
    // retries; without a root the collector can eat it mid-stream.
    let root = std::env::temp_dir().join(format!("enroll-root-{host}"));
    nix::gc_root(&toplevel, &root)?;
    let key = identity::key_file(seed, &resolved.lock.cluster, host)?;
    let token = mint_token()?;
    // The lock spells the relay as a string; parse once for the endpoint, keep
    // the raw form as the medium's fallback when no home relay is observed.
    let relay_decl = resolved.lock.relay.clone();
    let relay = Relay::parse_opt(relay_decl.as_deref())?;

    let offer = Offer {
        cluster: resolved.lock.cluster.clone(),
        host: host.to_string(),
        key: key.to_string(),
        closure: toplevel.display().to_string(),
        secrets: born_secrets(seed, &resolved, host)?,
    };

    tokio::runtime::Runtime::new()?.block_on(async {
        let ep = endpoint(relay.as_ref(), vec![ALPN.to_vec()], Some(SESSION_PORT)).await?;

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
        let img_path = medium_out
            .map(Path::to_path_buf)
            .unwrap_or_else(|| std::env::temp_dir().join(format!("enroll-{host}.img")));
        medium_image(&medium, &img_path)?;
        println!("{host}: medium → {}", img_path.display());
        println!(
            "{host}: attach it to the installer (a VM's second drive, or dd to a stick), \
             boot the enroll image"
        );
        println!(
            "{host}: enrollment wipes the installer's sole free disk — this session is the consent"
        );

        loop {
            let incoming = match ep.accept().await {
                Some(incoming) => incoming,
                None => bail!("endpoint closed before any installer dialed"),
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
                    let _ = std::fs::remove_file(&img_path);
                    let _ = std::fs::remove_file(&root);
                    return Ok(());
                }
                Err(e) => {
                    println!("{host}: enrollment failed — {e:#}");
                    println!("{host}: still open — the installer retries on its own");
                }
            }
        }
    })
}

/// Send the offer line and the closure as one NAR export, then read the
/// installer's verdict from the same stream.
async fn deliver(
    offer: &Offer,
    toplevel: &Path,
    mut send: iroh::endpoint::SendStream,
    recv: &mut BufReader<iroh::endpoint::RecvStream>,
) -> Result<String> {
    let mut header = serde_json::to_vec(offer)?;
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
    let mut verdict = String::new();
    recv.read_line(&mut verdict)
        .await
        .context("reading the verdict")?;
    let done: Done = match serde_json::from_str(&verdict) {
        Ok(done) => done,
        Err(_) => {
            streamed.context("streaming the closure")?;
            bail!("the installer sent no verdict");
        }
    };
    if !done.ok {
        bail!("{}", done.detail);
    }
    Ok(done.detail)
}

/// What the host is born holding: every root-tree sealed secret's plaintext
/// and the derived credentials its roles read.
fn born_secrets(seed: &Seed, resolved: &crate::resolve::Resolved, host: &str) -> Result<Vec<Born>> {
    use base64::Engine;
    let b64 = &base64::engine::general_purpose::STANDARD;
    let entry = &resolved.lock.hosts[host];
    let mut out = Vec::new();
    for (dst, plain) in secret::root_payloads(seed, &resolved.root, &entry.features)? {
        out.push(Born {
            dst,
            data: b64.encode(plain.as_slice()),
        });
    }
    for (dst, content) in deploy::derived(seed, resolved, host)? {
        out.push(Born {
            dst,
            data: b64.encode(content.as_bytes()),
        });
    }
    Ok(out)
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
