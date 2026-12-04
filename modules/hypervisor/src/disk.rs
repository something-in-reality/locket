//! [`write`]: a guest's disk, the image it boots copied with its credential on its ESP.

use std::fs::File;
use std::io::{self, Seek as _, SeekFrom, Write as _};
use std::ops::Range;
use std::path::Path;

use identity::{Credential, Host};

use crate::Error;

/// The file a guest's disk is in its directory, which the hypervisor boots.
pub(crate) const DISK: &str = "disk.raw";

/// Writes a new file at `path`, readable and writable by its owner alone: a copy of the raw GPT
/// disk `image` with `credential`, a host's credential's encoding, at the root of its ESP, named
/// [`Credential::NAME`], where the guest's first boot reads it.
///
/// The copy is a clone where the filesystem clones files, and the credential lands in the copy's
/// own blocks. It persists at `path` once complete, so a failure leaves nothing there. This
/// blocks.
///
/// # Errors
///
/// [`Error::Partitions`] and [`Error::Esp`] when `image` has no readable partition table with an
/// ESP, and [`Error::Io`] when the copy fails to write, which includes a file already at
/// `path`.
pub(crate) fn write(image: &Path, credential: &[u8], path: &Path) -> Result<(), Error> {
    let esp = esp(image)?;
    let disk = |source| Error::Io {
        path: path.to_owned(),
        source,
    };
    identity::file::create_new_from(image, path, 0o600, |file| {
        write_credential(file, esp, credential)
    })
    .map_err(disk)
}

/// Returns the bytes of the ESP of the GPT disk `image`.
fn esp(image: &Path) -> Result<Range<u64>, Error> {
    let partitions = |source| Error::Partitions {
        path: image.to_owned(),
        source,
    };
    let disk = gpt::GptConfig::new()
        .writable(false)
        .open(image)
        .map_err(partitions)?;
    let size = *disk.logical_block_size();
    let esp = disk
        .partitions()
        .values()
        .find(|partition| partition.part_type_guid == gpt::partition_types::EFI)
        .ok_or_else(|| Error::Esp {
            path: image.to_owned(),
        })?;
    let start = esp
        .bytes_start(size)
        .map_err(gpt::GptError::from)
        .map_err(partitions)?;
    let len = esp
        .bytes_len(size)
        .map_err(gpt::GptError::from)
        .map_err(partitions)?;
    Ok(start..start + len)
}

/// Writes `credential` as the file [`Credential::NAME`] at the root of the FAT volume at `bytes`
/// of `disk`, replacing any file of that name.
fn write_credential(disk: &mut File, bytes: Range<u64>, credential: &[u8]) -> io::Result<()> {
    disk.seek(SeekFrom::Start(0))?;
    let volume = fscommon::StreamSlice::new(disk, bytes.start, bytes.end)?;
    let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new())?;
    {
        let mut file = fat.root_dir().create_file(Credential::<Host>::NAME)?;
        file.truncate()?;
        file.write_all(credential)?;
        file.flush()?;
    }
    fat.unmount()
}
