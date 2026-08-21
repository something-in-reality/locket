//! The ESP: the partition the firmware reads. It carries the generic UKI at
//! the path a machine boots with no boot entry to read, and the host's
//! credential where systemd-stub finds it. Those two files are the whole of a
//! belmont machine before it has converged once, and the credential is the
//! only one of them that is this host's.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use fs_err::File;

use fatfs::{FatType, FileSystem, FormatVolumeOptions, FsOptions, ReadWriteSeek};

use protocol::{CREDENTIAL, Credential, Format, Partition};

use crate::error::{Error, Result};

use crate::Uki;
use crate::image::disk::{self, Region};
use crate::image::encrypted;

/// What the firmware runs when nothing tells it otherwise, and what the first
/// converge installs the host's own loader from.
const BOOT: &str = "EFI/BOOT";

/// Where systemd-stub reads credentials.
///
/// The import into the initrd strips the `.cred` suffix, so the daemon asks for
/// the credential under the name protocol declares. That is the same name the
/// encrypted file embeds, and systemd checks the two against each other.
const CREDENTIALS: &str = "loader/credentials";

/// Returns the ESP's size: the minimum the layout puts under it, which is
/// what first boot would grow it to in any case.
pub(super) fn size(section: &Partition) -> Result<u64> {
    let declared = section
        .size_min_bytes
        .as_deref()
        .ok_or_else(|| Error::declared("the layout gives the esp no minimum size"))?;
    disk::bytes(declared)
}

/// Formats the ESP and writes what a machine boots from into it.
pub(super) fn write(
    region: &mut Region<'_>,
    section: &Partition,
    uki: &Uki,
    credential: &Credential,
) -> Result<()> {
    if section.format != Format::Vfat {
        return Err(Error::declared(format!(
            "expected the esp formatted `vfat`, found `{}`",
            section.format
        )));
    }
    let uki = uki.path();
    let mut source = File::open(uki)?;
    let boot = machine(uki, &mut source)?;

    // FAT32 whatever the size: it is the filesystem the UEFI spec gives a
    // fixed disk's ESP.
    fatfs::format_volume(
        &mut *region,
        FormatVolumeOptions::new()
            .fat_type(FatType::Fat32)
            .volume_label(volume_label(section.label.as_str())),
    )
    .map_err(Error::assembly("formatting the esp"))?;
    let fs = FileSystem::new(&mut *region, FsOptions::new())
        .map_err(Error::assembly("opening the esp"))?;

    {
        let root = fs.root_dir();

        let mut boot_file = directory(&root, BOOT)?
            .create_file(boot)
            .map_err(Error::assembly("creating the boot file in the esp"))?;
        source.rewind()?;
        io::copy(&mut source, &mut boot_file)
            .and_then(|_| boot_file.flush())
            .map_err(Error::assembly("writing the uki into the esp"))?;

        let name = format!("{CREDENTIAL}.cred");
        let mut credential_file = directory(&root, CREDENTIALS)?
            .create_file(&name)
            .map_err(Error::assembly("creating the credential in the esp"))?;
        credential_file
            .write_all(encrypted::encrypt(CREDENTIAL, credential.encode().as_slice()).as_bytes())
            .and_then(|()| credential_file.flush())
            .map_err(Error::assembly("writing the credential into the esp"))?;
    }

    fs.unmount().map_err(Error::assembly("closing the esp"))?;
    Ok(())
}

/// Returns the removable-media file name the firmware runs, read out of the
/// UKI's own PE header.
///
/// An image cannot carry a boot file naming a machine its kernel was not built
/// for.
fn machine<R: Read + Seek>(path: &Path, uki: &mut R) -> Result<&'static str> {
    let refused = |found: &str| {
        Error::realised(format!(
            "expected a PE binary for x86_64 or aarch64 at {}, found {found}",
            path.display()
        ))
    };
    let mut dos = [0u8; 64];
    uki.read_exact(&mut dos)
        .map_err(|_| refused("fewer bytes than a PE header"))?;
    if &dos[..2] != b"MZ" {
        return Err(refused("no PE binary"));
    }
    let header = u32::from_le_bytes(dos[0x3c..0x40].try_into().expect("four bytes"));
    uki.seek(SeekFrom::Start(u64::from(header)))?;
    let mut coff = [0u8; 6];
    uki.read_exact(&mut coff)
        .map_err(|_| refused("no PE header"))?;
    if &coff[..4] != b"PE\0\0" {
        return Err(refused("no PE signature"));
    }
    match u16::from_le_bytes([coff[4], coff[5]]) {
        0x8664 => Ok("BOOTX64.EFI"),
        0xaa64 => Ok("BOOTAA64.EFI"),
        other => Err(refused(&format!("the machine {other:#06x}"))),
    }
}

/// Opens `path` under `root`, creating the directories along it. FAT has no
/// `mkdir -p`.
fn directory<'a, T: ReadWriteSeek>(
    root: &fatfs::Dir<'a, T>,
    path: &str,
) -> Result<fatfs::Dir<'a, T>> {
    let mut names = path.split('/');
    let mut dir = root
        .create_dir(names.next().expect("a path names one directory"))
        .map_err(Error::assembly("creating a directory in the esp"))?;
    for name in names {
        dir = dir
            .create_dir(name)
            .map_err(Error::assembly("creating a directory in the esp"))?;
    }
    Ok(dir)
}

/// Returns `label` as a FAT volume label: eleven upper-case bytes, padded
/// with spaces.
fn volume_label(label: &str) -> [u8; 11] {
    let mut name = [b' '; 11];
    for (slot, byte) in name.iter_mut().zip(label.bytes()) {
        *slot = byte.to_ascii_uppercase();
    }
    name
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn pe(machine_kind: u16, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0u8; 64];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&64u32.to_le_bytes());
        bytes.extend_from_slice(b"PE\0\0");
        bytes.extend_from_slice(&machine_kind.to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    fn written(bytes: &[u8]) -> std::fs::File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.rewind().unwrap();
        file
    }

    #[test]
    fn boot_file_is_the_machine_the_uki_is_for() {
        assert_eq!(
            machine(Path::new("uki.efi"), &mut written(&pe(0x8664, b""))).unwrap(),
            "BOOTX64.EFI"
        );
        assert_eq!(
            machine(Path::new("uki.efi"), &mut written(&pe(0xaa64, b""))).unwrap(),
            "BOOTAA64.EFI"
        );
    }

    #[test]
    fn file_that_is_no_uki_is_refused() {
        let mut elf = vec![0u8; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        let err = machine(Path::new("uki.efi"), &mut written(&elf))
            .unwrap_err()
            .to_string();
        assert!(err.contains("found no PE binary"), "{err}");

        let mut truncated = pe(0x8664, b"");
        truncated[0x3c..0x40].copy_from_slice(&4096u32.to_le_bytes());
        let err = machine(Path::new("uki.efi"), &mut written(&truncated))
            .unwrap_err()
            .to_string();
        assert!(err.contains("found no PE header"), "{err}");

        let err = machine(Path::new("uki.efi"), &mut written(&pe(0x01c2, b"")))
            .unwrap_err()
            .to_string();
        assert!(err.contains("0x01c2"), "{err}");
    }

    #[test]
    fn volume_label_is_eleven_upper_case_bytes() {
        assert_eq!(&volume_label("esp"), b"ESP        ");
        assert_eq!(&volume_label("a-very-long-partition"), b"A-VERY-LONG");
    }
}
