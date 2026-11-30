//! The host's secrets: each secret rekeyed for the host among its managed files, opened with the
//! host's seed into a new directory on `/run`, the tmpfs NixOS mounts, which one link then names,
//! as agenix and sops-nix swap theirs. Each opened secret sits at `<owner>/<path>` below the
//! directory, owned by its owner and the owner's group and readable by its owner alone; each
//! `<owner>` directory is its owner's, mode 0500, so no other user lists the names below it;
//! `lib.compose` links the path below the owner's home to it through the link, so every such path
//! names an opened secret while the process restarts and opens them again.

use std::fs::Permissions;
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt as _, chown};
use std::path::Path;

use anyhow::{Context as _, Result};
use identity::{Host, Seed};
use protocol::process::{Content, File};

/// The mode of an opened secret: read by its owner.
const MODE: u32 = 0o400;

/// The mode of an owner's directory: read and searched by its owner.
const OWNER: u32 = 0o500;

/// The prefix of a generation's directory, which tells it apart from the link beside it.
const GENERATION: &str = ".tmp";

/// Opens each secret among `files` with `seed` into a new directory below `<link>.d`, in memory,
/// points `link` at it, and removes every other generation there.
///
/// # Errors
///
/// A secret that fails to open, an owner the host lacks, and the directories or the link failing to
/// write.
pub(crate) fn open(files: &[File], seed: &Seed<Host>, link: &Path) -> Result<()> {
    let generations = link.with_extension("d");
    fs_err::create_dir_all(&generations)?;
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
            .with_context(|| format!("opening the secret of {file}"))?;
        let owner = uzers::get_user_by_name(file.owner.as_str())
            .with_context(|| format!("expected the user `{}` on the host", file.owner))?;
        let (uid, gid) = (owner.uid(), owner.primary_group_id());
        let owned = directory.join(file.owner.as_str());
        let path = file.path.below(&owned);
        let parent = path.parent().unwrap_or(&owned);
        fs_err::create_dir_all(parent)?;
        chown(&owned, Some(uid), Some(gid))?;
        fs_err::set_permissions(&owned, Permissions::from_mode(OWNER))?;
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
