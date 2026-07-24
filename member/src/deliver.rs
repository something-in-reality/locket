//! Pushed secrets, the receiving end: the member accepts the deliver ALPN
//! and reads palm's one-line bundle straight off the stream. Every bundle is
//! verified against the lock-distributed key before a byte is parsed, then
//! opened with this host's own identity and installed at its placements.

use std::process::Stdio;

use anyhow::{Context, Result, bail};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::protocol::{AcceptError, ProtocolHandler};
use palm::converge::deliver::{Ack, Push, Signed};
use palm::seed::secret;
use tokio::io::{AsyncBufReadExt, BufReader};
use tracing::{info, warn};

/// The wire is palm's — its constant names it.
pub use palm::converge::deliver::ALPN;

/// This host's opener, delivered at birth and every deploy.
const IDENTITY: &str = "/var/lib/secrets/identity.age";

/// The deliver door: one verified bundle per stream, one verdict line back.
#[derive(Debug, Clone)]
pub struct Door {
    key: ed25519_dalek::VerifyingKey,
}

impl Door {
    pub fn new(key: ed25519_dalek::VerifyingKey) -> Self {
        Self { key }
    }
}

impl ProtocolHandler for Door {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        while let Ok((send, recv)) = connection.accept_bi().await {
            let key = self.key;
            tokio::spawn(async move {
                if let Err(e) = handle(send, recv, &key).await {
                    warn!(error = format!("{e:#}"), "push refused");
                }
            });
        }
        Ok(())
    }
}

async fn handle(
    mut send: SendStream,
    recv: RecvStream,
    key: &ed25519_dalek::VerifyingKey,
) -> Result<()> {
    let mut recv = BufReader::new(recv);
    let mut line = String::new();
    recv.read_line(&mut line)
        .await
        .context("reading the push")?;
    let outcome = install_bundle(&line, key);
    let ack = match &outcome {
        Ok(n) => Ack {
            ok: true,
            detail: format!("{n} installed"),
        },
        Err(e) => Ack {
            ok: false,
            detail: format!("{e:#}"),
        },
    };
    let mut verdict = serde_json::to_vec(&ack)?;
    verdict.push(b'\n');
    send.write_all(&verdict).await.ok();
    send.finish().ok();
    outcome.map(|_| ())
}

fn install_bundle(line: &str, key: &ed25519_dalek::VerifyingKey) -> Result<usize> {
    use base64::Engine;
    use ed25519_dalek::Verifier;
    let b64 = &base64::engine::general_purpose::STANDARD;

    let signed: Signed = serde_json::from_str(line).context("parsing the envelope")?;
    let payload = b64
        .decode(&signed.payload)
        .context("decoding the payload")?;
    let sig = ed25519_dalek::Signature::from_slice(
        &hex::decode(&signed.sig).context("decoding the signature")?,
    )
    .context("signature shape")?;
    key.verify(&payload, &sig)
        .map_err(|_| anyhow::anyhow!("signature does not verify — not palm's push"))?;

    let push: Push = serde_json::from_slice(&payload).context("parsing the bundle")?;
    let identity = std::fs::read_to_string(IDENTITY)
        .with_context(|| format!("reading {IDENTITY} — was this host born complete?"))?;
    let mut installed = 0;
    for f in &push.files {
        let sealed = b64
            .decode(&f.data)
            .with_context(|| format!("decoding the seal for {}", f.dst))?;
        let plain = secret::open_with_identity(&identity, &sealed)
            .with_context(|| format!("{} — sealed to this host?", f.dst))?;
        install(f, &plain).with_context(|| f.dst.clone())?;
        installed += 1;
    }
    info!(count = installed, "secrets installed");
    Ok(installed)
}

/// Root writes at the real paths — the accounts exist on a running system.
fn install(f: &palm::converge::deliver::Sealed, plain: &[u8]) -> Result<()> {
    use std::io::Write;
    for dir in &f.dirs {
        run(std::process::Command::new("install")
            .args(["-d", "-m", "755", "-o", &f.owner, "-g", &f.group, dir]))?;
    }
    let mut child = std::process::Command::new("install")
        .args([
            "-D",
            "-m",
            "600",
            "-o",
            &f.owner,
            "-g",
            &f.group,
            "/dev/stdin",
            &f.dst,
        ])
        .stdin(Stdio::piped())
        .spawn()
        .context("spawning install")?;
    child
        .stdin
        .take()
        .context("install stdin")?
        .write_all(plain)
        .context("writing plaintext")?;
    if !child.wait().context("waiting for install")?.success() {
        bail!("install failed");
    }
    Ok(())
}

fn run(cmd: &mut std::process::Command) -> Result<()> {
    let status = cmd.status().context("running install -d")?;
    if !status.success() {
        bail!("install -d exited with {status}");
    }
    Ok(())
}

pub fn verifying_key(hex_key: &str) -> Result<ed25519_dalek::VerifyingKey> {
    let bytes: [u8; 32] = hex::decode(hex_key.trim())
        .context("deliver key is not hex")?
        .try_into()
        .map_err(|_| anyhow::anyhow!("deliver key is not 32 bytes"))?;
    ed25519_dalek::VerifyingKey::from_bytes(&bytes).context("deliver key shape")
}

#[cfg(test)]
mod tests {
    use super::*;
    use palm::Seed;
    use palm::converge::deliver::signed_line;
    use palm::seed::identity;

    #[test]
    fn a_forged_bundle_is_refused_before_parsing() {
        let seed = Seed::test_only([7u8; 32]);
        let key = verifying_key(&identity::deliver_key(&seed, "dev").unwrap()).unwrap();

        let good = String::from_utf8(signed_line(&seed, "dev", b"{}").unwrap()).unwrap();
        // Valid signature over an empty Push shape fails only at bundle parse,
        // proving verification precedes parsing…
        assert!(install_bundle(&good, &key).is_err());

        // …and a wrong-cluster signature dies at the signature itself.
        let forged = String::from_utf8(signed_line(&seed, "prod", b"{}").unwrap()).unwrap();
        let err = install_bundle(&forged, &key).unwrap_err();
        assert!(err.to_string().contains("signature"), "{err:#}");
    }
}
