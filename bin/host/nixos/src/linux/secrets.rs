//! The host's secrets: each sealed copy the host input places, opened with the host's seed into a
//! directory on a tmpfs. Each opened copy sits at its destination below the directory, owned by
//! the file's owner and group and readable by its owner alone; `lib.compose` links the destination
//! to it.

use std::fs::Permissions;
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt as _, chown};
use std::path::Path;

use anyhow::{Context as _, Result};
use identity::{Host, Seed};
use lock::placement::{Content, File};

/// The mode of an opened copy: read by its owner.
const MODE: u32 = 0o400;

/// Opens each sealed copy among `files` with `seed` into `directory`, which is emptied first.
///
/// # Errors
///
/// A copy that fails to open, an owner or group the host lacks, and the directory failing to
/// write.
pub(crate) fn open(files: &[File], seed: &Seed<Host>, directory: &Path) -> Result<()> {
    if directory.exists() {
        fs_err::remove_dir_all(directory)?;
    }
    fs_err::create_dir_all(directory)?;
    for file in files {
        let Content::Copy(copy) = &file.content else {
            continue;
        };
        let parts = copy.associated_data.each_ref().map(String::as_bytes);
        let plaintext = seed
            .open(&parts, &copy.sealed)
            .with_context(|| format!("opening the secret of {}", file.destination))?;
        let path = directory.join(file.destination.trim_start_matches('/'));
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
    Ok(())
}
