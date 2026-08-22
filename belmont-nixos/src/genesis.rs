//! Genesis: the converge that happens before any log exists. A host that
//! bootstraps with its closure in the pool boots straight into it (the UKI's
//! cmdline names the toplevel), and what remains is ownership: the closure
//! registered in the nix database and the generation set, so every later
//! deploy switches from a registered generation. The decision is a read of the
//! disk on every boot, never a flag: the genesis pointer the pool carries and
//! the absence of a system profile. First boot is not special and a re-image
//! is a non-event.

use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use protocol::{Pool, StorePath};

use crate::switch;

/// A genesis due: the toplevel the pool names, and the registration that
/// makes its paths valid to nix.
#[derive(Debug, PartialEq)]
pub(crate) struct Genesis {
    /// The closure the pool's pointer names.
    pub toplevel: StorePath,
    /// The `nix-store --load-db` material beside it.
    registration: PathBuf,
}

/// Returns the genesis due: a pool carrying a genesis closure, on a machine
/// with no system generation yet.
///
/// Anything else needs nothing here: a log-converged host, or a genesis host
/// on its second boot. The profile read here is [`switch::PROFILE`], the one
/// every converge sets, which is what makes the check and the commit point
/// one reading.
pub(crate) fn due() -> Option<Genesis> {
    due_at(
        Path::new(Pool::declared().mount),
        Path::new(switch::PROFILE),
    )
}

/// Returns the genesis due, reading the pool at `pool_root` against
/// `profile`.
///
/// The pointer is parsed here, so a pool naming anything but a store path is a
/// pool this daemon converges nothing from and the host waits for the log.
fn due_at(pool_root: &Path, profile: &Path) -> Option<Genesis> {
    let toplevel = std::fs::read_link(pool_root.join(Pool::declared().toplevel)).ok()?;
    let toplevel = StorePath::try_from(toplevel.as_path()).ok()?;
    (!profile.exists()).then(|| Genesis {
        toplevel,
        registration: pool_root.join(Pool::declared().registration),
    })
}

/// Enacts it: loads the shipped registration into the nix database, switches,
/// and records the generation last.
///
/// The switch installs the bootloader an ESP that has only ever held the UKI
/// lacks.
///
/// The profile is the commit point the check above reads, so a kill anywhere
/// before it leaves the same genesis due, and every step replays clean:
/// load-db is additive, the install idempotent, the running system already
/// this closure.
pub(crate) async fn converge(genesis: &Genesis) -> Result<()> {
    let registration = File::open(&genesis.registration)
        .with_context(|| format!("opening {}", genesis.registration.display()))?;
    belmont_nix::load_db(registration).await?;
    switch::switch_to(&PathBuf::from(&genesis.toplevel), true).await?;
    Ok(belmont_nix::set_profile(Path::new(switch::PROFILE), &genesis.toplevel).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The check is two observations: the pointer the pool carries, and the
    // profile the first switch writes. Each alone decides nothing.
    #[test]
    fn genesis_is_due_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        let pool_root = dir.path().join("pool");
        let profile = dir.path().join("profiles").join("system");
        std::fs::create_dir_all(&pool_root).unwrap();

        // A pool with no pointer is a log-converged host's.
        assert_eq!(due_at(&pool_root, &profile), None);

        // A pointer naming anything but a store path is nothing to converge
        // from.
        std::os::unix::fs::symlink("/pool/toplevel", pool_root.join(Pool::declared().toplevel))
            .unwrap();
        assert_eq!(due_at(&pool_root, &profile), None);
        std::fs::remove_file(pool_root.join(Pool::declared().toplevel)).unwrap();

        let named = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-nixos-system";
        std::os::unix::fs::symlink(named, pool_root.join(Pool::declared().toplevel)).unwrap();
        let due = due_at(&pool_root, &profile).unwrap();
        assert_eq!(due.toplevel.to_string(), named);
        assert_eq!(
            due.registration,
            pool_root.join(Pool::declared().registration)
        );

        // The switch wrote the profile: the same check now finds nothing due.
        std::fs::create_dir_all(profile.parent().unwrap()).unwrap();
        std::fs::write(&profile, b"").unwrap();
        assert_eq!(due_at(&pool_root, &profile), None);
    }
}
