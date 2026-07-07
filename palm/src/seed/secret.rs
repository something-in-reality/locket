//! Deploy-time secret delivery: `.secret` files are encrypted at rest to the
//! cluster key and decrypted by palm at deploy — plaintext only in the
//! seed-holder's process. No per-host key; placement follows the config model.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::str::FromStr;

use anyhow::{Context, Result, anyhow, bail};
use zeroize::Zeroizing;

use crate::lock::File;
use crate::lock::manifest::FeaturePath;
use crate::lock::resolve::{placed_home, placed_root, rel, tree_of, walk};
use crate::seed::identity::{self, Seed};

/// Decrypt every `.secret` the host's features carry and write plaintext to its
/// tree-derived destination. `humans` are non-root users; a `home/` secret is
/// delivered to each, a `root/` secret once at `/`. Returns the delivered
/// destinations, so the caller reports the whole delivery as one fact.
pub fn deliver(
    seed: &Seed,
    root: &Path,
    features: &[FeaturePath],
    humans: &[String],
) -> Result<Vec<String>> {
    let identity = age::x25519::Identity::from_str(&identity::secret_identity(seed)?)
        .map_err(|e| anyhow!("cluster secret identity: {e}"))?;
    let placements = placements(root, features, humans)?;
    for f in &placements {
        let sealed =
            std::fs::read(root.join(&f.src)).with_context(|| format!("reading {}", f.src))?;
        let plain = decrypt(&sealed, &identity)
            .with_context(|| format!("{} — is it sealed to the cluster secret key?", f.src))?;
        write_secret(&plain, f)?;
    }
    Ok(placements.into_iter().map(|f| f.dst).collect())
}

// Reuses non-secret placement primitives so secret and config placement share
// one model — the tree is the sole source of destination and owner.
pub(crate) fn placements(
    root: &Path,
    features: &[FeaturePath],
    humans: &[String],
) -> Result<Vec<File>> {
    let mut out = Vec::new();
    for f in features {
        let unit = root.join("features").join(f.as_str());
        for p in walk(&unit)? {
            if p.extension().is_none_or(|x| x != "secret") {
                continue;
            }
            let Some((tree, sub)) = tree_of(&unit, &p) else {
                continue;
            };
            let sub = sub.strip_suffix(".secret").unwrap_or(&sub).to_string();
            let src = rel(root, &p)?;
            match tree {
                "home" => {
                    let targets = match f.as_str().strip_prefix("users/") {
                        Some(user) => vec![user.to_string()],
                        None => humans.to_vec(),
                    };
                    for u in &targets {
                        out.push(placed_home(u, src.clone(), &sub));
                    }
                }
                "root" => out.push(placed_root(src.clone(), &sub)),
                _ => {}
            }
        }
    }
    Ok(out)
}

/// Every root-tree secret's opened plaintext with its destination — what
/// enrollment sends so a host is born complete. Home-tree secrets are not
/// here: their owners' uids exist only on the running system.
pub fn root_payloads(
    seed: &Seed,
    root: &Path,
    features: &[FeaturePath],
) -> Result<Vec<(String, Zeroizing<Vec<u8>>)>> {
    let identity = age::x25519::Identity::from_str(&identity::secret_identity(seed)?)
        .map_err(|e| anyhow!("cluster secret identity: {e}"))?;
    let mut out = Vec::new();
    for f in placements(root, features, &[])? {
        if f.owner != "root" {
            continue;
        }
        let sealed =
            std::fs::read(root.join(&f.src)).with_context(|| format!("reading {}", f.src))?;
        let plain = decrypt(&sealed, &identity)
            .with_context(|| format!("{} — is it sealed to the cluster secret key?", f.src))?;
        out.push((f.dst, plain));
    }
    Ok(out)
}

/// Seal plaintext to the seed's secret recipient — the bytes a `.secret`
/// file holds at rest. Bytes in, bytes out: no trimming, no framing.
pub fn seal(seed: &Seed, plain: &[u8]) -> Result<Vec<u8>> {
    let recipient = age::x25519::Recipient::from_str(&identity::secret_recipient(seed)?)
        .map_err(|e| anyhow!("cluster secret recipient: {e}"))?;
    let mut sealed = Vec::new();
    let mut w = age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
        .map_err(|e| anyhow!("age encryptor: {e}"))?
        .wrap_output(&mut sealed)
        .map_err(|e| anyhow!("age wrap: {e}"))?;
    w.write_all(plain).context("sealing plaintext")?;
    w.finish().context("finishing seal")?;
    Ok(sealed)
}

/// Open a sealed `.secret` with the seed — the inverse of [`seal`].
pub fn open(seed: &Seed, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let identity = age::x25519::Identity::from_str(&identity::secret_identity(seed)?)
        .map_err(|e| anyhow!("cluster secret identity: {e}"))?;
    decrypt(sealed, &identity)
}

fn decrypt(sealed: &[u8], identity: &age::x25519::Identity) -> Result<Zeroizing<Vec<u8>>> {
    let mut plain = Zeroizing::new(Vec::new());
    age::Decryptor::new(sealed)
        .map_err(|e| anyhow!("reading age header: {e}"))?
        .decrypt(std::iter::once(identity as &dyn age::Identity))
        .map_err(|e| anyhow!("decrypting: {e}"))?
        .read_to_end(&mut plain)
        .context("reading decrypted stream")?;
    Ok(plain)
}

fn write_secret(plain: &[u8], f: &File) -> Result<()> {
    for dir in &f.dirs {
        run(
            Command::new("sudo").args([
                "install", "-d", "-m", "755", "-o", &f.owner, "-g", &f.group, dir,
            ]),
            "creating secret directory",
        )?;
    }
    let mut child = Command::new("sudo")
        .args([
            "install",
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
        .with_context(|| format!("installing secret {}", f.dst))?;
    child
        .stdin
        .take()
        .context("secret install: no stdin")?
        .write_all(plain)
        .context("writing secret plaintext")?;
    if !child
        .wait()
        .context("waiting for secret install")?
        .success()
    {
        bail!("installing secret to {} failed", f.dst);
    }
    Ok(())
}

fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd.status().with_context(|| format!("running {what}"))?;
    if !status.success() {
        bail!("{what} exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_opens_what_seal_sealed() {
        let seed = Seed::test_only([7u8; 32]);
        let sealed = seal(&seed, b"dop_v1_secret").expect("seal");

        let id = age::x25519::Identity::from_str(&identity::secret_identity(&seed).unwrap())
            .expect("identity");
        assert_eq!(decrypt(&sealed, &id).unwrap().as_slice(), b"dop_v1_secret");
    }
}
