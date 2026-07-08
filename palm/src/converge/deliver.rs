//! Pushed secrets: the pull-path's missing half. palm reseals every secret a
//! remote host carries to that host's own recipient, signs the bundle, and
//! pushes it over the deliver door — so a changed secret reaches hosts palm
//! never converges directly, and `rotate` moves values, not just envelopes.

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::Seed;
use crate::lock::resolve::Resolved;
use crate::mesh::{Relay, dial, endpoint};
use crate::seed::{identity, secret};

pub const ALPN: &[u8] = b"012/deliver/0";

/// One file of a push: ciphertext sealed to the receiving host, with the
/// placement facts the daemon installs under. Nothing here is secret — the
/// seal is the confidentiality, the signature is the authenticity.
#[derive(Serialize, Deserialize)]
pub struct Sealed {
    pub dst: String,
    pub owner: String,
    pub group: String,
    #[serde(default)]
    pub dirs: Vec<String>,
    /// base64 of the age ciphertext.
    pub data: String,
}

/// The signed payload: `payload` is the JSON of a [`Push`], base64; `sig` is
/// palm's ed25519 signature over those exact bytes, hex. The daemon verifies
/// against the lock-distributed key before parsing anything.
#[derive(Serialize, Deserialize)]
pub struct Signed {
    pub payload: String,
    pub sig: String,
}

#[derive(Serialize, Deserialize)]
pub struct Push {
    pub host: String,
    pub files: Vec<Sealed>,
}

/// The daemon's one-line verdict back.
#[derive(Serialize, Deserialize)]
pub struct Ack {
    pub ok: bool,
    pub detail: String,
}

/// Reseal and push every secret `host` carries over `runtime` (the
/// ceremony's one). Returns the count delivered.
pub fn push_secrets(
    seed: &Seed,
    resolved: &Resolved,
    host: &str,
    runtime: &tokio::runtime::Runtime,
) -> Result<usize> {
    use base64::Engine;
    let b64 = &base64::engine::general_purpose::STANDARD;
    let cluster = &resolved.lock.cluster;
    let entry = &resolved.lock.hosts[host];
    let humans: Vec<String> = entry
        .users
        .iter()
        .map(|u| u.name.clone())
        .filter(|n| n != "root")
        .collect();

    let mut files = Vec::new();
    for (file, plain) in secret::born_payloads(seed, &resolved.root, &entry.features, &humans)? {
        files.push(Sealed {
            data: b64.encode(secret::reseal_for_host(seed, cluster, host, &plain)?),
            dst: file.dst,
            owner: file.owner,
            group: file.group,
            dirs: file.dirs,
        });
    }
    for (dst, content) in super::deploy::derived(seed, resolved, host)? {
        files.push(Sealed {
            data: b64.encode(secret::reseal_for_host(
                seed,
                cluster,
                host,
                content.as_bytes(),
            )?),
            dst,
            owner: "root".to_string(),
            group: "root".to_string(),
            dirs: Vec::new(),
        });
    }
    let count = files.len();
    if count == 0 {
        return Ok(0);
    }

    let payload = serde_json::to_vec(&Push {
        host: host.to_string(),
        files,
    })?;
    let line = signed_line(seed, cluster, &payload)?;

    let id = entry.endpoint.to_string();
    let relay = Relay::parse_opt(resolved.lock.relay.as_deref())?;
    runtime.block_on(async {
        let ep = endpoint(relay.as_ref(), Vec::new(), None).await?;
        let conn = dial(&ep, &id, &[], relay.as_ref(), ALPN).await?;
        let (mut send, recv) = conn.open_bi().await.context("opening the deliver stream")?;
        send.write_all(&line).await.context("pushing the bundle")?;
        send.finish().context("finishing the push")?;
        let mut recv = BufReader::new(recv);
        let mut verdict = String::new();
        recv.read_line(&mut verdict)
            .await
            .context("reading the verdict")?;
        let ack: Ack = serde_json::from_str(&verdict).context("parsing the verdict")?;
        if !ack.ok {
            bail!("{}", ack.detail);
        }
        ep.close().await;
        Ok::<_, anyhow::Error>(())
    })?;
    Ok(count)
}

/// Sign `payload` and frame it as the one line the daemon reads.
pub fn signed_line(seed: &Seed, cluster: &str, payload: &[u8]) -> Result<Vec<u8>> {
    use base64::Engine;
    use ed25519_dalek::Signer;
    let sig = identity::deliver_signing(seed, cluster)?.sign(payload);
    let mut line = serde_json::to_vec(&Signed {
        payload: base64::engine::general_purpose::STANDARD.encode(payload),
        sig: hex::encode(sig.to_bytes()),
    })?;
    line.push(b'\n');
    Ok(line)
}

/// Every host in the lock that isn't this machine — the set a push reaches.
pub fn remote_hosts(resolved: &Resolved) -> Vec<String> {
    let local = local_hostname();
    resolved
        .lock
        .hosts
        .keys()
        .map(|h| h.as_str().to_string())
        .filter(|h| Some(h.as_str()) != local.as_deref())
        .collect()
}

fn local_hostname() -> Option<String> {
    std::fs::read_to_string(Path::new("/proc/sys/kernel/hostname"))
        .ok()
        .map(|s| s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signature_binds_the_exact_bytes() {
        use ed25519_dalek::Verifier;
        let seed = Seed::test_only([7u8; 32]);
        let line = signed_line(&seed, "dev", b"payload").unwrap();
        let signed: Signed = serde_json::from_slice(&line).unwrap();

        let vk_hex = identity::deliver_key(&seed, "dev").unwrap();
        let vk = ed25519_dalek::VerifyingKey::from_bytes(
            &hex::decode(vk_hex).unwrap().try_into().unwrap(),
        )
        .unwrap();
        let sig = ed25519_dalek::Signature::from_slice(&hex::decode(&signed.sig).unwrap()).unwrap();
        assert!(vk.verify(b"payload", &sig).is_ok());
        assert!(vk.verify(b"tampered", &sig).is_err());
    }
}
