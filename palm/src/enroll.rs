//! Enrollment: a newborn host receives everything it *is* over one stream —
//! its identity key, its target disk, and closure #1 as a NAR export. The
//! operator carries the newborn's ephemeral endpoint id from its console to
//! `palm enroll`; iroh authenticates the rest. The seed never travels.

use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail};
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMap, RelayMode, RelayUrl};
use serde::{Deserialize, Serialize};

use crate::identity::{self, Seed};
use crate::{effects, resolve};

pub const ALPN: &[u8] = b"012/enroll/0";

/// What the seed-holder offers the newborn, as one JSON line; the closure's
/// NAR export stream follows until the stream finishes. The key rides an
/// iroh channel encrypted to the endpoint the operator read off the console.
#[derive(Serialize, Deserialize)]
pub struct Offer {
    pub cluster: String,
    pub host: String,
    /// Whole target device; the newborn partitions it per the metal contract.
    pub disk: String,
    /// The host's iroh secret, hex — becomes `/var/lib/irohd/iroh.key`.
    pub key: String,
    /// The toplevel store path the NAR stream realises.
    pub closure: String,
}

/// The newborn's verdict, as one JSON line back.
#[derive(Serialize, Deserialize)]
pub struct Done {
    pub ok: bool,
    pub detail: String,
}

/// Bind an ephemeral endpoint: relay when the cluster has one, mDNS for the
/// same-LAN case. Both sides of enrollment bind this shape — the newborn
/// accepts the enroll ALPN, the seed-holder accepts nothing. Identity is the
/// connection, not the key, so the key is never stored.
pub async fn endpoint(relay: Option<&str>, alpns: Vec<Vec<u8>>) -> Result<Endpoint> {
    let relay = relay
        .map(|url| {
            url.parse::<RelayUrl>()
                .with_context(|| format!("`{url}` is not a relay url"))
        })
        .transpose()?;
    let builder = || {
        let relay_mode = match &relay {
            Some(url) => RelayMode::Custom(RelayMap::from(url.clone())),
            None => RelayMode::Disabled,
        };
        Endpoint::builder(presets::Minimal)
            .alpns(alpns.clone())
            .relay_mode(relay_mode)
    };
    match builder()
        .address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder())
        .bind()
        .await
    {
        Ok(endpoint) => Ok(endpoint),
        Err(e) => {
            tracing::warn!(error = %e, "mdns unavailable — continuing without local discovery");
            builder().bind().await.context("binding iroh endpoint")
        }
    }
}

/// Enroll `host` at the newborn listening on `endpoint`: build closure #1,
/// derive the host's identity, and send both over the enrollment stream.
pub fn run(seed: &Seed, cluster: &Path, host: &str, endpoint_id: &str) -> Result<()> {
    let id: EndpointId = endpoint_id
        .parse()
        .with_context(|| format!("`{endpoint_id}` is not an endpoint id"))?;

    let resolved = resolve::resolve(seed, cluster)?;
    let entry = resolved.lock.hosts.get(host).with_context(|| {
        format!(
            "cluster `{}` declares no host `{host}`",
            resolved.lock.cluster
        )
    })?;
    let disk = entry
        .disk
        .clone()
        .with_context(|| format!("host `{host}` declares no disk — enrollment must partition"))?;

    let toplevel = effects::nix_build(&resolved.root, &resolved.path, host, "toplevel")?;
    let key = identity::key_file(seed, &resolved.lock.cluster, host)?;

    let offer = Offer {
        cluster: resolved.lock.cluster.clone(),
        host: host.to_string(),
        disk,
        key: key.to_string(),
        closure: toplevel.display().to_string(),
    };
    let relay = resolved.lock.relay_url.clone();

    tokio::runtime::Runtime::new()?.block_on(async {
        let ep = endpoint(relay.as_deref(), Vec::new()).await?;
        let mut addr = EndpointAddr::new(id);
        if let Some(url) = &relay {
            addr = addr.with_relay_url(url.parse::<RelayUrl>().context("relay url")?);
        }
        println!("{host}: dialing {id}");
        let conn = ep
            .connect(addr, ALPN)
            .await
            .context("dialing the newborn — is it on this network?")?;
        let (mut send, mut recv) = conn.open_bi().await.context("opening the enroll stream")?;

        let mut header = serde_json::to_vec(&offer)?;
        header.push(b'\n');
        send.write_all(&header).await.context("sending the offer")?;

        // The closure as one NAR export: requisites first (-qR is
        // topological), so the newborn imports in one pass.
        let paths = std::process::Command::new("nix-store")
            .args(["-qR"])
            .arg(&toplevel)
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
        println!("{host}: streaming closure {}", offer.closure);
        // A cut stream means the newborn stopped reading to report — its
        // verdict, not the transport error, is the story then.
        let streamed = tokio::io::copy(&mut nar, &mut send).await;
        if streamed.is_ok() {
            let status = export.wait().await.context("waiting for export")?;
            if !status.success() {
                bail!("nix-store --export exited with {status}");
            }
            // EOF tells the newborn the closure is whole; it installs, then
            // speaks.
            send.finish().context("finishing the stream")?;
        }
        let reply = recv
            .read_to_end(64 * 1024)
            .await
            .context("reading the verdict")?;
        let done: Done = match serde_json::from_slice(&reply) {
            Ok(done) => done,
            Err(_) => {
                streamed.context("streaming the closure")?;
                bail!("{host}: the newborn sent no verdict");
            }
        };
        if !done.ok {
            bail!("{host}: enrollment failed — {}", done.detail);
        }
        println!("{host}: enrolled — {}", done.detail);
        conn.close(0u32.into(), b"done");
        ep.close().await;
        Ok(())
    })
}
