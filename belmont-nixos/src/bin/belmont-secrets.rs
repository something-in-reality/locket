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

/// A directory on the way to one principal's secrets: traversable by the
/// owner that reads what it leads to, and by nobody else.
const DIR_MODE: u32 = 0o500;

/// The same directory where a secret under it grants its group a read: the
/// group traverses too, which is what makes that grant reach the file.
const GROUP_DIR_MODE: u32 = 0o710;

/// A directory two principals share leads to both of their secrets, so it
/// belongs to neither: root owns it, and it is traversal only.
const SHARED_DIR_MODE: u32 = 0o711;

/// The bit in a declared mode that names the group a reader.
const GROUP_READ: u32 = 0o040;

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

impl Secret {
    /// The declared mode, as a number — the file's own, and the source of
    /// the group bit the directories leading to it follow.
    fn mode(&self) -> Result<u32> {
        u32::from_str_radix(&self.mode, 8)
            .with_context(|| format!("`{}` is not an octal mode", self.mode))
    }
}

/// Who reaches a directory on the way to a secret: the principal that owns
/// what lies under it, and whether that principal's group reaches it too —
/// which is exactly whether a secret under it was granted to the group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reach {
    owner: (u32, u32),
    group: bool,
}

impl Reach {
    /// A directory's mode: the owner alone, the owner and its group where a
    /// secret under it grants one, and traversal alone where two principals
    /// share the way through.
    fn mode(reach: Option<Reach>) -> u32 {
        match reach {
            Some(Reach { group: true, .. }) => GROUP_DIR_MODE,
            Some(_) => DIR_MODE,
            None => SHARED_DIR_MODE,
        }
    }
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

    let placed: Vec<(PathBuf, Reach)> = secrets
        .iter()
        .map(|secret| Ok((under(root, &secret.target)?, reach(secret)?)))
        .collect::<Result<_>>()?;

    for (dir, reach) in directories(&placed, root) {
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        if let Some(Reach {
            owner: (uid, gid), ..
        }) = reach
        {
            chown(&dir, Some(uid), Some(gid))
                .with_context(|| format!("owning {}", dir.display()))?;
        }
        std::fs::set_permissions(&dir, Permissions::from_mode(Reach::mode(reach)))
            .with_context(|| format!("setting the mode of {}", dir.display()))?;
    }

    for (secret, (target, reach)) in secrets.iter().zip(placed) {
        open(secret, identity, &target, reach.owner)
            .with_context(|| format!("opening {}", secret.target.display()))?;
    }
    Ok(())
}

/// Every directory on the way to a destination, shallowest first, with what
/// reaches it — `None` where two principals' secrets share it, which makes
/// it a way through and nobody's to read. A directory leading to several of
/// one principal's secrets opens as far as the widest of them: one
/// group-readable secret under it is what its group has to walk to.
fn directories(placed: &[(PathBuf, Reach)], root: &Path) -> Vec<(PathBuf, Option<Reach>)> {
    let mut claimed: BTreeMap<PathBuf, Option<Reach>> = BTreeMap::new();
    for (target, reach) in placed {
        let mut dir = target.clone();
        while dir.pop() && dir != root {
            claimed
                .entry(dir.clone())
                .and_modify(|held| {
                    *held = match *held {
                        Some(held) if held.owner == reach.owner => Some(Reach {
                            owner: held.owner,
                            group: held.group || reach.group,
                        }),
                        _ => None,
                    };
                })
                .or_insert(Some(*reach));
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

    let mode = secret.mode()?;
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

/// What reaches a declared secret: its owner and group as numbers, and
/// whether the mode grants that group a read. A name the host does not know
/// is a placement naming a principal no module creates, refused here rather
/// than left as a root-owned file the consumer cannot read.
fn reach(secret: &Secret) -> Result<Reach> {
    Ok(Reach {
        owner: (uid(&secret.owner)?, gid(&secret.group)?),
        group: secret.mode()? & GROUP_READ != 0,
    })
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

    fn placed(paths: &[(&str, (u32, u32))]) -> Vec<(PathBuf, Reach)> {
        paths
            .iter()
            .map(|(p, owner)| {
                (
                    PathBuf::from(p),
                    Reach {
                        owner: *owner,
                        group: false,
                    },
                )
            })
            .collect()
    }

    fn owned(dirs: &[(PathBuf, Option<Reach>)], path: &str) -> Option<Reach> {
        dirs.iter()
            .find(|(p, _)| p == Path::new(path))
            .unwrap_or_else(|| panic!("{path} is on the way to a secret"))
            .1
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
        let dyl = Reach {
            owner: (1000, 100),
            group: false,
        };
        assert_eq!(
            dirs,
            [
                "/run/belmont-secrets/home",
                "/run/belmont-secrets/home/dyl",
                "/run/belmont-secrets/home/dyl/.config",
                "/run/belmont-secrets/home/dyl/.config/git",
                "/run/belmont-secrets/home/dyl/.ssh",
            ]
            .map(|p| (PathBuf::from(p), Some(dyl)))
        );
        assert_eq!(Reach::mode(Some(dyl)), 0o500);
    }

    /// The fixture lock's two placements, one of them granted to a group:
    /// the directories leading to an owner-only secret stay owner-only, and
    /// the ones leading to a group-readable secret let that group walk to
    /// it. A directory the two share is still nobody's, traversal alone.
    #[test]
    fn a_directory_opens_as_far_as_the_secret_under_it() {
        let dirs = directories(
            &[
                (
                    PathBuf::from("/run/belmont-secrets/var/lib/secrets/nix-access-tokens"),
                    Reach {
                        owner: (0, 0),
                        group: false,
                    },
                ),
                (
                    PathBuf::from("/run/belmont-secrets/home/dyl/.config/git/token"),
                    Reach {
                        owner: (1000, 100),
                        group: true,
                    },
                ),
            ],
            Path::new(ROOT_DIR),
        );

        for dir in [
            "/run/belmont-secrets/var",
            "/run/belmont-secrets/var/lib",
            "/run/belmont-secrets/var/lib/secrets",
        ] {
            assert_eq!(Reach::mode(owned(&dirs, dir)), 0o500, "{dir}");
        }
        for dir in [
            "/run/belmont-secrets/home",
            "/run/belmont-secrets/home/dyl",
            "/run/belmont-secrets/home/dyl/.config",
            "/run/belmont-secrets/home/dyl/.config/git",
        ] {
            assert_eq!(Reach::mode(owned(&dirs, dir)), 0o710, "{dir}");
        }
    }

    /// One principal's group-readable secret and owner-only secret under one
    /// directory: the group still has to walk through it to reach the one it
    /// was granted.
    #[test]
    fn a_directory_over_two_secrets_opens_as_far_as_the_wider() {
        let owner = (1000, 100);
        let dirs = directories(
            &[
                (
                    PathBuf::from("/run/belmont-secrets/home/dyl/.config/git/token"),
                    Reach { owner, group: true },
                ),
                (
                    PathBuf::from("/run/belmont-secrets/home/dyl/.ssh/key"),
                    Reach {
                        owner,
                        group: false,
                    },
                ),
            ],
            Path::new(ROOT_DIR),
        );
        assert_eq!(
            Reach::mode(owned(&dirs, "/run/belmont-secrets/home/dyl")),
            0o710
        );
        assert_eq!(
            Reach::mode(owned(&dirs, "/run/belmont-secrets/home/dyl/.ssh")),
            0o500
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
        assert_eq!(owned(&dirs, "/run/belmont-secrets/srv"), None);
        assert_eq!(Reach::mode(None), 0o711);
        assert_eq!(
            owned(&dirs, "/run/belmont-secrets/srv/a"),
            Some(Reach {
                owner: (1000, 100),
                group: false
            })
        );
    }

    /// A mode is what the declaration spells, and the group bit in it is
    /// what a declaration grants a group.
    #[test]
    fn the_declared_mode_is_octal() {
        let secret = |mode: &str| Secret {
            source: PathBuf::from("/nix/store/0-sealed"),
            target: PathBuf::from("/run/belmont-secrets/etc/k"),
            owner: "root".into(),
            group: "root".into(),
            mode: mode.into(),
        };
        assert_eq!(secret("0400").mode().unwrap(), 0o400);
        assert_eq!(secret("0400").mode().unwrap() & GROUP_READ, 0);
        assert_eq!(secret("0440").mode().unwrap() & GROUP_READ, GROUP_READ);
        assert!(secret("rw-------").mode().is_err());
    }
}
