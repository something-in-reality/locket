//! Genesis — the converge that happens before any log exists. A host born
//! with its closure in the pool boots straight into it (the UKI's cmdline
//! names the toplevel); what is left owing is ownership: the closure
//! registered in the nix database and the generation set, so every later
//! deploy switches from solid ground. On a log host the broker is inside
//! that closure, so the normal loop's first log open finds it listening.
//!
//! The decision is a look at the disk on every boot — the genesis pointer
//! the pool carries ([`protocol::pool`]) and the absence of a system
//! profile — never a flag, so first boot is not special and a re-image is
//! a non-event.

use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use protocol::pool;

use crate::switch;

/// The system profile whose absence marks a machine that has never owned a
/// generation.
const PROFILE: &str = "/nix/var/nix/profiles/system";

/// A genesis due: the toplevel the pool names, and the registration that
/// makes its paths valid to nix.
#[derive(Debug, PartialEq)]
pub struct Genesis {
    pub toplevel: PathBuf,
    registration: PathBuf,
}

/// The look: a pool carrying a genesis closure, on a machine with no system
/// generation yet. Anything else — a log-converged host, or a genesis host
/// on its second boot — owes nothing here.
pub fn due() -> Option<Genesis> {
    due_at(Path::new(pool::MOUNT), Path::new(PROFILE))
}

fn due_at(pool_root: &Path, profile: &Path) -> Option<Genesis> {
    let toplevel = std::fs::read_link(pool_root.join(pool::TOPLEVEL)).ok()?;
    (!profile.exists()).then(|| Genesis {
        toplevel,
        registration: pool_root.join(pool::REGISTRATION),
    })
}

/// Enact it: load the shipped registration into the nix database, switch —
/// installing the bootloader an ESP that has only ever held the UKI lacks —
/// and record the generation last. The profile is the commit point the look
/// above reads, so a kill anywhere before it leaves the same genesis due,
/// and every step replays clean: load-db is additive, the install
/// idempotent, the running system already this closure.
pub fn converge(genesis: &Genesis) -> Result<()> {
    let registration = File::open(&genesis.registration)
        .with_context(|| format!("opening {}", genesis.registration.display()))?;
    switch::register(registration)?;
    switch::switch_to(&genesis.toplevel, true)?;
    switch::set_profile(&genesis.toplevel)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The look is two observations: the pointer the pool carries, and the
    /// profile the first switch writes. Each alone decides nothing.
    #[test]
    fn genesis_is_due_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        let pool_root = dir.path().join("pool");
        let profile = dir.path().join("profiles").join("system");
        std::fs::create_dir_all(&pool_root).unwrap();

        // A pool with no pointer is a log-converged host's.
        assert_eq!(due_at(&pool_root, &profile), None);

        std::os::unix::fs::symlink("/nix/store/x-toplevel", pool_root.join(pool::TOPLEVEL))
            .unwrap();
        let due = due_at(&pool_root, &profile).unwrap();
        assert_eq!(due.toplevel, Path::new("/nix/store/x-toplevel"));
        assert_eq!(due.registration, pool_root.join(pool::REGISTRATION));

        // The switch wrote the profile: the same look now finds nothing due.
        std::fs::create_dir_all(profile.parent().unwrap()).unwrap();
        std::fs::write(&profile, b"").unwrap();
        assert_eq!(due_at(&pool_root, &profile), None);
    }
}
