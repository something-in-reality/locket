//! Pushed secrets, the receiving end: a loopback listener the network daemon
//! fronts on the deliver ALPN. Every bundle is verified against the
//! lock-distributed key before a byte is parsed, then opened with this
//! host's own identity and installed at its placements.

use std::process::Stdio;

use anyhow::{Context, Result, bail};
use palm::converge::deliver::{Ack, Push, Signed};
use palm::seed::secret;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tracing::{info, warn};

/// Where the network daemon's deliver tunnel lands.
const ADDR: &str = "127.0.0.1:8014";

/// This host's opener, delivered at birth and every deploy.
const IDENTITY: &str = "/var/lib/secrets/identity.age";

pub async fn serve() -> Result<()> {
    let key = match std::env::var("PALM_DELIVER_KEY") {
        Ok(hex) => verifying_key(&hex)?,
        // A closure predating the deliver fact: refuse pushes rather than
        // accept them unverified.
        Err(_) => {
            warn!("no deliver key in the environment — pushed secrets refused");
            return Ok(());
        }
    };
    let listener = TcpListener::bind(ADDR)
        .await
        .with_context(|| format!("binding {ADDR}"))?;
    info!(addr = ADDR, "accepting pushed secrets");
    loop {
        let (stream, _) = listener.accept().await.context("accepting a push")?;
        if let Err(e) = handle(stream, &key).await {
            warn!(error = format!("{e:#}"), "push refused");
        }
    }
}

async fn handle(stream: TcpStream, key: &ed25519_dalek::VerifyingKey) -> Result<()> {
    let (recv, mut send) = stream.into_split();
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

fn verifying_key(hex_key: &str) -> Result<ed25519_dalek::VerifyingKey> {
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
