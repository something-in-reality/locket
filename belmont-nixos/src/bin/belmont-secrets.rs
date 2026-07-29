//! belmont-secrets — the opener: the sealed files a closure carries, opened
//! into tmpfs as the host they were sealed to. One shot per activation,
//! before anything that reads an opened path.
//!
//! The whole of it is derivation: the credential systemd hands over carries
//! `host_root`, `mesh::secret_identity` turns that into the age identity the
//! `.secret` files were sealed to, and every entry the closure declares is
//! decrypted to its destination under `/run/belmont-secrets`. Consumers see
//! their own known path — composition symlinks it here — so nothing but this
//! program knows where the plaintext lives, and a reboot removes all of it.
//!
//! The tree is rebuilt from nothing on every run: what a previous generation
//! opened is state, and state here is derived.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::{File, Permissions};
use std::io::Read;
use std::os::unix::fs::{PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use protocol::Credential;
use serde::Deserialize;
use zeroize::Zeroizing;

const USAGE: &str = "usage: belmont-secrets <secrets.json>";

/// Where every opened file lands. Its other expression is `belmont.secrets`'
/// target prefix in `nix/compose.nix`; the two live one crate apart, and the
/// manifest below is what carries the agreement between them.
const ROOT: &str = "/run/belmont-secrets";

/// A directory on the way to a secret: traversable by the principal that
/// owns what it leads to, and readable by nobody else.
const DIR_MODE: u32 = 0o500;

/// A directory two principals share leads to both of their secrets, so it
/// belongs to neither: root owns it, and it is traversal only.
const SHARED_DIR_MODE: u32 = 0o711;

/// One sealed file and where it opens — the composer's `belmont.secrets`
/// entry, rendered to JSON in the closure beside the sealed bytes it names.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Secret {
    /// The sealed bytes in the store: a closure reference, so the file
    /// travels with the system that declares it.
    source: PathBuf,
    /// The absolute destination under [`ROOT`].
    target: PathBuf,
    owner: String,
    group: String,
    /// The destination's mode, as the declaration spells it (`0400`).
    mode: String,
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let manifest = match (args.next(), args.next()) {
        (Some(path), None) => PathBuf::from(path),
        _ => bail!(USAGE),
    };
    let secrets: Vec<Secret> = serde_json::from_slice(
        &std::fs::read(&manifest)
            .with_context(|| format!("reading the secrets manifest {}", manifest.display()))?,
    )
    .with_context(|| format!("parsing the secrets manifest {}", manifest.display()))?;

    let credential = Credential::from_boot()?;
    let identity = age::x25519::Identity::from_str(&mesh::secret_identity(&credential.host_root))
        .map_err(|e| anyhow::anyhow!("deriving this host's age identity: {e}"))?;

    open_all(&secrets, &identity, Path::new(ROOT))?;
    println!(
        "belmont-secrets: {} sealed file(s) opened under {ROOT}",
        secrets.len()
    );
    Ok(())
}

/// Rebuild `root` from the declarations: the directories each destination
/// needs, then every file decrypted into place.
fn open_all(secrets: &[Secret], identity: &age::x25519::Identity, root: &Path) -> Result<()> {
    match std::fs::remove_dir_all(root) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("clearing {}", root.display())),
    }
    std::fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
    std::fs::set_permissions(root, Permissions::from_mode(SHARED_DIR_MODE))
        .with_context(|| format!("setting the mode of {}", root.display()))?;

    let placed: Vec<(PathBuf, (u32, u32))> = secrets
        .iter()
        .map(|secret| Ok((under(root, &secret.target)?, principal(secret)?)))
        .collect::<Result<_>>()?;

    for (dir, principal) in directories(&placed, root) {
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        match principal {
            Some((uid, gid)) => {
                chown(&dir, Some(uid), Some(gid))
                    .with_context(|| format!("owning {}", dir.display()))?;
                std::fs::set_permissions(&dir, Permissions::from_mode(DIR_MODE))
            }
            None => std::fs::set_permissions(&dir, Permissions::from_mode(SHARED_DIR_MODE)),
        }
        .with_context(|| format!("setting the mode of {}", dir.display()))?;
    }

    for (secret, (target, principal)) in secrets.iter().zip(placed) {
        open(secret, identity, &target, principal)
            .with_context(|| format!("opening {}", secret.target.display()))?;
    }
    Ok(())
}

/// Every directory on the way to a destination, shallowest first, with the
/// principal it belongs to — `None` where two principals' secrets share it,
/// which makes it a way through and nobody's to read.
fn directories(
    placed: &[(PathBuf, (u32, u32))],
    root: &Path,
) -> Vec<(PathBuf, Option<(u32, u32)>)> {
    let mut claimed: BTreeMap<PathBuf, Option<(u32, u32)>> = BTreeMap::new();
    for (target, principal) in placed {
        let mut dir = target.clone();
        while dir.pop() && dir != root {
            claimed
                .entry(dir.clone())
                .and_modify(|held| {
                    if *held != Some(*principal) {
                        *held = None;
                    }
                })
                .or_insert(Some(*principal));
        }
    }
    claimed.into_iter().collect()
}

/// Decrypt one sealed file to its destination, owned and moded as declared.
/// The file is created before it carries any bytes, so no window exists
/// where plaintext sits under a wider mode than the declaration.
fn open(
    secret: &Secret,
    identity: &age::x25519::Identity,
    target: &Path,
    (uid, gid): (u32, u32),
) -> Result<()> {
    let sealed = std::fs::read(&secret.source)
        .with_context(|| format!("reading the sealed {}", secret.source.display()))?;
    let mut plain = Zeroizing::new(Vec::new());
    age::Decryptor::new(sealed.as_slice())
        .map_err(|e| anyhow::anyhow!("reading the age header: {e}"))?
        .decrypt(std::iter::once(identity as &dyn age::Identity))
        .map_err(|e| {
            anyhow::anyhow!(
                "{e} — this host is not among the recipients; \
                 palm secret --reseal names the placement it was sealed to",
            )
        })?
        .read_to_end(&mut plain)
        .context("reading the decrypted stream")?;

    let mode = u32::from_str_radix(&secret.mode, 8)
        .with_context(|| format!("`{}` is not an octal mode", secret.mode))?;
    File::create(target).with_context(|| format!("creating {}", target.display()))?;
    std::fs::set_permissions(target, Permissions::from_mode(mode))
        .with_context(|| format!("setting the mode of {}", target.display()))?;
    chown(target, Some(uid), Some(gid)).with_context(|| format!("owning {}", target.display()))?;
    std::fs::write(target, plain.as_slice())
        .with_context(|| format!("writing {}", target.display()))
}

/// A declared destination, rebased under `root`. Absolute by construction —
/// the composer writes the target already prefixed — and held to it here,
/// because a relative one would escape the tmpfs the whole design rests on.
fn under(root: &Path, target: &Path) -> Result<PathBuf> {
    target
        .strip_prefix(root)
        .map(|rest| root.join(rest))
        .with_context(|| {
            format!(
                "the declared target {} lies outside {}",
                target.display(),
                root.display()
            )
        })
}

/// The declared owner and group, as numbers. A name the host does not know
/// is a placement naming a principal no module creates, refused here rather
/// than left as a root-owned file the consumer cannot read.
fn principal(secret: &Secret) -> Result<(u32, u32)> {
    Ok((uid(&secret.owner)?, gid(&secret.group)?))
}

fn uid(name: &str) -> Result<u32> {
    let c = CString::new(name).context("a user name holds a nul byte")?;
    // getpwnam returns a pointer into a static buffer this program reads
    // immediately and never keeps; the opener is single-threaded.
    let entry = unsafe { libc::getpwnam(c.as_ptr()) };
    if entry.is_null() {
        bail!("this host knows no user `{name}`");
    }
    Ok(unsafe { (*entry).pw_uid })
}

fn gid(name: &str) -> Result<u32> {
    let c = CString::new(name).context("a group name holds a nul byte")?;
    let entry = unsafe { libc::getgrnam(c.as_ptr()) };
    if entry.is_null() {
        bail!("this host knows no group `{name}`");
    }
    Ok(unsafe { (*entry).gr_gid })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT_DIR: &str = "/run/belmont-secrets";

    fn placed(paths: &[(&str, (u32, u32))]) -> Vec<(PathBuf, (u32, u32))> {
        paths
            .iter()
            .map(|(p, principal)| (PathBuf::from(p), *principal))
            .collect()
    }

    /// A destination is rebased under the tmpfs root and held to it: the
    /// composer writes the prefix, and anything else would put plaintext
    /// somewhere a reboot does not remove.
    #[test]
    fn a_target_outside_the_root_is_refused() {
        let root = Path::new(ROOT_DIR);
        assert_eq!(
            under(root, Path::new("/run/belmont-secrets/etc/k")).unwrap(),
            PathBuf::from("/run/belmont-secrets/etc/k")
        );
        let err = under(root, Path::new("/etc/k")).unwrap_err();
        assert!(format!("{err:#}").contains("lies outside"), "{err:#}");
    }

    /// Each directory belongs to the principal whose secrets it leads to,
    /// parents before children, and the root itself is nobody's to claim.
    #[test]
    fn a_directory_belongs_to_the_principal_it_leads_to() {
        let dirs = directories(
            &placed(&[
                (
                    "/run/belmont-secrets/home/dyl/.config/git/token",
                    (1000, 100),
                ),
                ("/run/belmont-secrets/home/dyl/.ssh/key", (1000, 100)),
            ]),
            Path::new(ROOT_DIR),
        );
        assert_eq!(
            dirs,
            [
                ("/run/belmont-secrets/home", Some((1000, 100))),
                ("/run/belmont-secrets/home/dyl", Some((1000, 100))),
                ("/run/belmont-secrets/home/dyl/.config", Some((1000, 100))),
                (
                    "/run/belmont-secrets/home/dyl/.config/git",
                    Some((1000, 100))
                ),
                ("/run/belmont-secrets/home/dyl/.ssh", Some((1000, 100))),
            ]
            .map(|(p, principal)| (PathBuf::from(p), principal))
        );
    }

    /// A directory two principals' secrets share is a way through and
    /// nobody's to read: it belongs to root, traversal only.
    #[test]
    fn a_shared_directory_belongs_to_neither() {
        let dirs = directories(
            &placed(&[
                ("/run/belmont-secrets/srv/a/token", (1000, 100)),
                ("/run/belmont-secrets/srv/b/token", (0, 0)),
            ]),
            Path::new(ROOT_DIR),
        );
        let shared = dirs
            .iter()
            .find(|(p, _)| p == Path::new("/run/belmont-secrets/srv"))
            .unwrap();
        assert_eq!(shared.1, None);
        assert!(
            dirs.iter()
                .any(|(p, held)| p == Path::new("/run/belmont-secrets/srv/a")
                    && *held == Some((1000, 100)))
        );
    }

    /// A mode is what the declaration spells and what the file carries.
    #[test]
    fn the_declared_mode_is_octal() {
        assert_eq!(u32::from_str_radix("0400", 8).unwrap(), 0o400);
        assert!(u32::from_str_radix("rw-------", 8).is_err());
    }
}
