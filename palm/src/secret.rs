//! secret — the one secret behaviour: deploy-time delivery.
//!
//! A `.secret` lives in its feature, encrypted at rest to the cluster secret
//! key (`identity::secret_recipient`). At deploy palm — holding the seed —
//! decrypts each consuming host's secrets and writes the plaintext to the same
//! tree-derived destination non-secret files use (`home/` under the user's
//! home, `root/` at the absolute path from `/`), so placement is one model.
//!
//! There is no per-host key and no committed per-host blob: the seed is the
//! sole decryptor, hosts decrypt nothing, and a delivered secret is plaintext
//! on the host, owned by the tree's principal.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::str::FromStr;

use anyhow::{Context, Result, anyhow, bail};

use crate::identity::{self, Seed};
use crate::lock::File;
use crate::manifest::FeaturePath;
use crate::resolve::{placed_home, placed_root, rel, tree_of, walk};

/// Decrypt every `.secret` the host's features carry and write the plaintext to
/// its tree-derived destination on the local host. `humans` are the host's
/// non-root users: a `home/` secret is delivered to each, a `root/` secret
/// once at `/`. The seed is the sole decryptor; the host decrypts nothing.
pub fn deliver(
    seed: &Seed,
    root: &Path,
    features: &[FeaturePath],
    humans: &[String],
) -> Result<()> {
    let identity = age::x25519::Identity::from_str(&identity::secret_identity(seed)?)
        .map_err(|e| anyhow!("cluster secret identity: {e}"))?;
    for f in placements(root, features, humans)? {
        let sealed =
            std::fs::read(root.join(&f.src)).with_context(|| format!("reading {}", f.src))?;
        let plain = decrypt(&sealed, &identity)
            .with_context(|| format!("{} — is it sealed to the cluster secret key?", f.src))?;
        write_secret(&plain, &f)?;
        println!("secret → {} ({}:{})", f.dst, f.owner, f.group);
    }
    Ok(())
}

/// Where every `.secret` under the host's features lands: the destination its
/// path implies with `.secret` dropped, owned by the tree. Reuses the
/// non-secret placement primitives, so secret and config placement cannot
/// drift — the tree is the one source of destination and owner.
fn placements(root: &Path, features: &[FeaturePath], humans: &[String]) -> Result<Vec<File>> {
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

fn decrypt(sealed: &[u8], identity: &age::x25519::Identity) -> Result<Vec<u8>> {
    let mut plain = Vec::new();
    age::Decryptor::new(sealed)
        .map_err(|e| anyhow!("reading age header: {e}"))?
        .decrypt(std::iter::once(identity as &dyn age::Identity))
        .map_err(|e| anyhow!("decrypting: {e}"))?
        .read_to_end(&mut plain)
        .context("reading decrypted stream")?;
    Ok(plain)
}

/// Writes one secret's plaintext to its destination on the local host: the
/// ancestor directories the placement names (0755) then the file itself
/// (0600), each `install`ed as root so owner and group are set in one step.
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

    /// What the cluster secret key seals, the same key opens — the seed is the
    /// sole decryptor, with no per-host key in the middle.
    #[test]
    fn delivery_opens_what_the_cluster_key_sealed() {
        let seed = Seed::test_only([7u8; 32]);
        let recipient =
            age::x25519::Recipient::from_str(&identity::secret_recipient(&seed).unwrap())
                .expect("recipient");
        let mut sealed = Vec::new();
        let mut w =
            age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
                .expect("encryptor")
                .wrap_output(&mut sealed)
                .expect("wrap");
        w.write_all(b"dop_v1_secret").expect("write");
        w.finish().expect("finish");

        let id = age::x25519::Identity::from_str(&identity::secret_identity(&seed).unwrap())
            .expect("identity");
        assert_eq!(decrypt(&sealed, &id).unwrap(), b"dop_v1_secret");
    }
}
