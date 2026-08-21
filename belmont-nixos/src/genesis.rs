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
use protocol::Pool;

use crate::switch;

/// A genesis due: the toplevel the pool names, and the registration that
/// makes its paths valid to nix.
#[derive(Debug, PartialEq)]
pub(crate) struct Genesis {
    /// The closure the pool's pointer names.
    pub toplevel: PathBuf,
    /// The `nix-store --load-db` material beside it.
    registration: PathBuf,
}

/// Returns the genesis due: a pool carrying a genesis closure, on a machine
/// with no system generation yet.
///
/// Anything else needs nothing here: a log-converged host, or a genesis host
/// on its second boot. The profile read here is the one
/// [`switch::set_profile`] writes, which is what makes the check and the
/// commit point the same fact.
pub(crate) fn due() -> Option<Genesis> {
    due_at(
        Path::new(Pool::declared().mount),
        Path::new(switch::PROFILE),
    )
}

/// Returns the genesis due, reading the pool at `pool_root` against
/// `profile`.
fn due_at(pool_root: &Path, profile: &Path) -> Option<Genesis> {
    let toplevel = std::fs::read_link(pool_root.join(Pool::declared().toplevel)).ok()?;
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
pub(crate) fn converge(genesis: &Genesis) -> Result<()> {
    let registration = File::open(&genesis.registration)
        .with_context(|| format!("opening {}", genesis.registration.display()))?;
    switch::register(registration)?;
    switch::switch_to(&genesis.toplevel, true)?;
    switch::set_profile(&genesis.toplevel)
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

        std::os::unix::fs::symlink(
            "/nix/store/x-toplevel",
            pool_root.join(Pool::declared().toplevel),
        )
        .unwrap();
        let due = due_at(&pool_root, &profile).unwrap();
        assert_eq!(due.toplevel, Path::new("/nix/store/x-toplevel"));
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
