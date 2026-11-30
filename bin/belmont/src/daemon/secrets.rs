//! The host's secrets: each secret rekeyed for the host among its managed files, opened with the
//! host's seed into a new directory held in memory, which one link then names, as agenix and
//! sops-nix swap theirs. The platform holds the directories in memory
//! (`platform::memory_directory`): a tmpfs on Linux, a RAM disk on macOS. Each opened secret sits
//! at its destination below the directory, owned by the file's owner and group and readable by
//! its owner alone; `lib.compose` links the destination to it through the link, so every
//! destination names an opened secret while the process restarts and opens them again.

use std::fs::Permissions;
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt as _, chown};
use std::path::Path;

use anyhow::{Context as _, Result};
use identity::{Host, Seed};
use protocol::process::{Content, File};

/// The mode of an opened secret: read by its owner.
const MODE: u32 = 0o400;

/// The prefix of a generation's directory, which tells it apart from what the filesystem keeps
/// beside it, as an HFS volume's `.fseventsd`.
const GENERATION: &str = ".tmp";

/// Opens each secret among `files` with `seed` into a new directory below `<link>.d`, which the
/// platform holds in memory, points `link` at it, and removes every other generation there.
///
/// # Errors
///
/// A secret that fails to open, an owner or group the host lacks, the directory in memory failing
/// to be held, and the directories or the link failing to write.
pub(crate) fn open(files: &[File], seed: &Seed<Host>, link: &Path) -> Result<()> {
    let generations = link.with_extension("d");
    crate::daemon::platform::memory_directory(&generations)?;
    let directory = tempfile::Builder::new()
        .prefix(GENERATION)
        .permissions(Permissions::from_mode(0o755))
        .tempdir_in(&generations)?
        .keep();
    let directory = directory.as_path();
    for file in files {
        let Content::Secret(secret) = &file.content else {
            continue;
        };
        let plaintext = secret
            .open(seed)
            .with_context(|| format!("opening the secret of {}", file.destination))?;
        let path = file.destination.below(directory);
        let parent = path.parent().unwrap_or(directory);
        fs_err::create_dir_all(parent)?;
        let uid = uzers::get_user_by_name(&file.owner)
            .with_context(|| format!("expected the user `{}` on the host", file.owner))?
            .uid();
        let gid = uzers::get_group_by_name(&file.group)
            .with_context(|| format!("expected the group `{}` on the host", file.group))?
            .gid();
        let mut opened = tempfile::NamedTempFile::new_in(parent)?;
        opened.write_all(&plaintext)?;
        opened
            .as_file()
            .set_permissions(Permissions::from_mode(MODE))?;
        chown(opened.path(), Some(uid), Some(gid))?;
        opened
            .persist(&path)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    let swapped = generations.join(".link");
    if swapped.exists() {
        fs_err::remove_file(&swapped)?;
    }
    fs_err::os::unix::fs::symlink(directory, &swapped)?;
    fs_err::rename(&swapped, link)?;
    for entry in fs_err::read_dir(&generations)? {
        let entry = entry?;
        let generation = entry.file_name().to_string_lossy().starts_with(GENERATION);
        if generation && entry.path() != directory {
            fs_err::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}
