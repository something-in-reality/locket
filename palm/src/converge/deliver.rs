//! Pushed secrets: the one secrets path. palm reseals every secret a host
//! carries to that host's own recipient, signs the bundle, and pushes it over
//! the deliver protocol — every enrolled host alike, the one palm stands on
//! included, so `rotate` moves values, not just envelopes.

use anyhow::{Context, Result, bail};
use iroh::SecretKey;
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
    for (dst, content) in derived(seed, resolved, host)? {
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
        let ep = endpoint(SecretKey::generate(), relay.as_ref(), 0).await?;
        let conn = dial(&ep, &id, relay.as_ref(), ALPN).await?;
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

/// The derived credentials `host`'s roles read, as `(destination, content)`.
pub(crate) fn derived(
    seed: &Seed,
    resolved: &Resolved,
    host: &str,
) -> Result<Vec<(String, zeroize::Zeroizing<String>)>> {
    let cluster = &resolved.lock.cluster;
    // Every host holds its own opener: pushed secret bundles are resealed to
    // it, and only it, before they travel.
    let mut out = vec![(
        "/var/lib/secrets/identity.age".to_string(),
        identity::host_secret_identity(seed, cluster, host)?,
    )];
    // Every member consumes the log.
    if resolved.lock.log.is_some() {
        out.push((
            "/var/lib/secrets/log.token".to_string(),
            identity::log_token(seed, cluster)?,
        ));
    }
    for role in crate::converge::roles::of_lock(&resolved.lock) {
        if role.holds(host)
            && let Some(credential) = role.credential
        {
            out.push((
                credential.dst.to_string(),
                (credential.derive)(seed, cluster)?,
            ));
        }
    }
    Ok(out)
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

    /// Delivery is every host's, not a role's: a host holding nothing is still
    /// pushed its own opener, so `/var/lib/secrets` is a member fact and the
    /// hardware persists it unconditionally.
    #[test]
    fn a_host_holding_no_role_is_delivered_its_opener() {
        let repo = tempfile::tempdir().expect("tempdir");
        let write = |rel: &str, body: &str| {
            let path = repo.path().join(rel);
            std::fs::create_dir_all(path.parent().expect("fixture parent")).expect("fixture dirs");
            std::fs::write(path, body).expect("fixture file");
        };
        write("features/base/default.nix", "{ }\n");
        write(
            "clusters/dev/cluster.toml",
            r#"
            [nixos]
            features = ["base"]

            [cluster.services]
            log = { hosts = ["a"] }
            builder = { hosts = ["a"] }

            [nixos.hosts.a]
            placement = "metal"
            architecture = "aarch64"
            features = []

            [nixos.hosts.b]
            placement = "metal"
            architecture = "aarch64"
            features = []
            "#,
        );

        let seed = Seed::test_only([7u8; 32]);
        let resolved = crate::lock::resolve::resolve(&seed, &repo.path().join("clusters/dev"))
            .expect("resolve");
        let destinations = |host| {
            derived(&seed, &resolved, host)
                .expect("derived")
                .into_iter()
                .map(|(dst, _)| dst)
                .collect::<Vec<_>>()
        };

        assert_eq!(
            destinations("b"),
            [
                "/var/lib/secrets/identity.age",
                "/var/lib/secrets/log.token"
            ]
        );
        // The role-carried credentials land beside them, on the host that holds
        // the role — the same directory, a longer list.
        assert!(
            destinations("a").contains(&"/var/lib/secrets/nix-signing.key".to_string()),
            "{:?}",
            destinations("a")
        );
    }
}
