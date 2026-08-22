//! Opening the generation's secrets: read the sealed placements the running
//! system carries, open each with the key this host's seed derives, and write
//! the plaintext into tmpfs, where every sealed placement links. The envelope
//! itself is `::secrets`, spelled from the crate root here because this module
//! shares its name.
//!
//! One moment, before the daemon serves anything: the unit's `ExecStartPre=`
//! runs it, and the unit's `restartTriggers` name the document, so the daemon
//! restarts — and the secrets reopen — exactly when a generation's sealed
//! placements change. That covers a boot, where tmpfs starts empty, and a
//! rotation, where the bytes move and nothing else does. A unit that consumes
//! a secret orders itself after `belmont-nixos.service`.

use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use identity::{Host, Seed};
use protocol::{Machine, Sealed};
use tracing::info;

/// The generation the system is running, by NixOS's own name for it.
///
/// The activation script writes it before it starts a unit, at a boot and at
/// a switch alike, so the document read here is always the one the running
/// system carries.
const CURRENT: &str = "/run/current-system";

/// The suffix a plaintext is staged under before it is renamed onto its
/// destination.
const STAGED: &str = ".belmont-staged";

/// The mode the directories on the way to a plaintext are created with.
///
/// They are traversed by the owner of the file below them and hold nothing
/// themselves; the plaintext carries the placement's own mode.
const TRAVERSED: u32 = 0o755;

/// Opens every sealed placement the running generation carries.
///
/// The ciphertext is a store path of that generation's closure and the key
/// comes off this host's seed, so the process that writes a plaintext holds
/// both, on the host, with no network in between.
///
/// # Errors
///
/// Names the document that does not read, the placement that does not open
/// under this host's key, or the owner the passwd database does not know.
pub(crate) fn open(seed: &Seed<Host>) -> Result<()> {
    let document = Path::new(CURRENT).join(Machine::declared().sealed);
    let placements: Vec<Sealed> = serde_json::from_slice(&fs_err::read(&document)?)
        .with_context(|| format!("reading the sealed placements in {}", document.display()))?;
    let key = seed.secret_key();
    for placement in &placements {
        let envelope = fs_err::read(&placement.envelope)?;
        let plaintext = ::secrets::open(&key, placement.src.as_bytes(), &envelope)
            .with_context(|| format!("opening `{}`", placement.src))?;
        write(placement, &plaintext)
            .with_context(|| format!("writing `{}`", placement.opened.display()))?;
    }
    info!(opened = placements.len(), "the generation's secrets");
    Ok(())
}

/// Writes one plaintext, replacing whatever stands there.
///
/// Staged beside the destination and renamed onto it, so a reader holds the
/// whole plaintext or the previous one. The staged file is created at the
/// placement's mode, held to it, and handed to its owner before the rename, so
/// the plaintext is never readable more widely than the placement says, for
/// any window at all.
fn write(placement: &Sealed, plaintext: &[u8]) -> Result<()> {
    let dir = placement
        .opened
        .parent()
        .with_context(|| format!("{} has no directory", placement.opened.display()))?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(TRAVERSED)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;

    let mut staged = placement.opened.clone().into_os_string();
    staged.push(STAGED);
    let staged = PathBuf::from(staged);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(placement.mode)
        .open(&staged)
        .with_context(|| format!("creating {}", staged.display()))?;
    file.write_all(plaintext)
        .and_then(|()| file.set_permissions(std::fs::Permissions::from_mode(placement.mode)))
        .and_then(|()| file.sync_all())
        .with_context(|| format!("writing {}", staged.display()))?;
    std::os::unix::fs::chown(&staged, Some(owner(placement)?), Some(group(placement)?))
        .with_context(|| format!("owning {}", staged.display()))?;
    fs_err::rename(&staged, &placement.opened)?;
    Ok(())
}

/// Returns the id of the user a placement belongs to.
///
/// The activation that creates a user runs before it restarts this unit, so a
/// name the placement states is a name the passwd database holds.
fn owner(placement: &Sealed) -> Result<u32> {
    uzers::get_user_by_name(&placement.owner)
        .map(|user| user.uid())
        .with_context(|| format!("this host knows no user `{}`", placement.owner))
}

/// Returns the id of the group a placement belongs to.
fn group(placement: &Sealed) -> Result<u32> {
    uzers::get_group_by_name(&placement.group)
        .map(|group| group.gid())
        .with_context(|| format!("this host knows no group `{}`", placement.group))
}
