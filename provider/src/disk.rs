//! A host's credential on a volume of its own ([`volume`]): the small disk a provider attaches to
//! a machine it makes, which the host's system mounts at systemd's credential store,
//! `/run/credstore`, so its unit imports the file as systemd's credential `locket`.

use std::io::{self, Cursor, Write};

/// The name of the credential's file at the root of a [`volume`]: systemd's credential `locket`.
pub const CREDENTIAL: &str = "locket";

/// The label of a volume that carries a credential, which a host's system finds it by.
pub const VOLUME_LABEL: &[u8; 11] = b"locket     ";

/// The size of a [`volume`]: a FAT12 volume with room for the one file.
pub const VOLUME: u64 = 1 << 20;

/// Returns a FAT volume of [`VOLUME`] bytes labelled [`VOLUME_LABEL`], holding `credential` as
/// [`CREDENTIAL`] at its root.
///
/// # Errors
///
/// Where the volume fails to format or write.
pub fn volume(credential: &[u8]) -> io::Result<Vec<u8>> {
    let mut volume = Cursor::new(vec![0; VOLUME as usize]);
    let options = fatfs::FormatVolumeOptions::new().volume_label(*VOLUME_LABEL);
    fatfs::format_volume(&mut volume, options)?;
    volume.set_position(0);
    let fat = fatfs::FileSystem::new(&mut volume, fatfs::FsOptions::new())?;
    {
        let mut file = fat.root_dir().create_file(CREDENTIAL)?;
        file.write_all(credential)?;
        file.flush()?;
    }
    fat.unmount()?;
    Ok(volume.into_inner())
}
