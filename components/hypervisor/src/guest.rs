//! A Mac's guests in the directory the provider is granted: which of them the locket made, the
//! plan, and the writing of a guest's disk.
//!
//! A guest's own directory, `<host>/`, holds its disk, [`DISK`], which the hypervisor boots once
//! it exists, and [`MADE`], what the provider made it as, which marks it as the locket's. A disk
//! is written beside its place and linked there once whole, so the hypervisor never boots part
//! of one.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Seek as _, SeekFrom, Write as _};
use std::path::Path;

use locket::Blob;
use locket::declaration::Platform;
use locket::machine::{Machine, Ports};
use locket::provider::Change;
use provider::Failure;
use serde::{Deserialize, Serialize};

/// The file of a guest's disk in its directory.
pub(crate) const DISK: &str = "disk.raw";

/// The file a guest's disk is written to before it is linked as [`DISK`].
pub(crate) const PART: &str = "disk.raw.part";

/// The file of what the provider made a guest as, in its directory.
pub(crate) const MADE: &str = "locket.json";

/// What the provider made a guest as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Made {
    /// The mark of the locket that made it.
    pub(crate) mark: String,
    pub(crate) platform: Platform,
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) image: Blob,
    pub(crate) ports: Ports,
}

impl Made {
    /// Returns what `machine` is made as, by the locket marked `mark`.
    pub(crate) fn of(machine: &Machine, mark: &str) -> Made {
        Made {
            mark: mark.to_owned(),
            platform: machine.platform,
            settings: machine.settings.clone(),
            image: machine.image.clone(),
            ports: machine.ports.clone(),
        }
    }

    /// Returns the machine of `host` made as this: with no credential, which leaves the
    /// operator's process only inside the guest, and no address.
    pub(crate) fn machine(self, host: String) -> Machine {
        Machine {
            host,
            platform: self.platform,
            settings: self.settings,
            image: self.image,
            credential: Vec::new(),
            addresses: Vec::new(),
            ports: self.ports,
        }
    }
}

/// Returns the guests in `directory` that the locket marked `mark` made: each whose own
/// directory holds its disk and [`MADE`] with that mark.
///
/// # Errors
///
/// Where `directory` fails to list, or a guest's [`MADE`] to read.
pub(crate) fn held(directory: &Path, mark: &str) -> io::Result<Vec<Machine>> {
    let mut held = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let Ok(host) = entry.file_name().into_string() else { continue };
        let guest = entry.path();
        let made = match fs::read(guest.join(MADE)) {
            Ok(made) => made,
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => continue,
            Err(error) => return Err(error),
        };
        let Ok(made) = serde_json::from_slice::<Made>(&made) else { continue };
        if made.mark == mark && guest.join(DISK).exists() {
            held.push(made.machine(host));
        }
    }
    held.sort_by(|a, b| a.host.cmp(&b.host));
    Ok(held)
}

/// Returns the changes that make the Mac, whose guests the locket made are `held`, run
/// `stated`. A guest is made once; what it runs, and how much of the Mac, its systems decide.
/// Nothing stands before a guest's ports on its Mac, so its ports change nothing.
///
/// # Errors
///
/// [`Failure::Refused`] for a stated guest of a platform other than `aarch64-linux`.
pub(crate) fn plan(stated: Vec<Machine>, held: Vec<Machine>) -> Result<Vec<Change<Machine>>, Failure> {
    if let Some(machine) = stated.iter().find(|machine| machine.platform != Platform::Aarch64Linux) {
        return Err(Failure::Refused(format!(
            "guest `{}` is `{}`, and a Mac's guests are `aarch64-linux`",
            machine.host,
            machine.platform.as_str()
        )));
    }
    Ok(provider::diff(stated, held, |machine| machine.host.clone(), |_, _| true))
}

/// A guest's disk being written: its bytes in order, the runs of zeros among them left as holes.
#[derive(Debug)]
pub(crate) struct Disk {
    file: File,
    position: u64,
}

impl Disk {
    /// Creates the file at `path` for a disk, replacing one there.
    ///
    /// # Errors
    ///
    /// Where the file fails to be created.
    pub(crate) fn create(path: &Path) -> io::Result<Disk> {
        Ok(Disk { file: File::create(path)?, position: 0 })
    }

    /// Writes the disk's next `bytes`.
    ///
    /// # Errors
    ///
    /// Where the file fails to write.
    pub(crate) fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.iter().any(|&byte| byte != 0) {
            self.file.seek(SeekFrom::Start(self.position))?;
            self.file.write_all(bytes)?;
        }
        self.position += bytes.len() as u64;
        Ok(())
    }

    /// Ends the disk at `size` bytes, writes `credential` on its ESP, and flushes it.
    ///
    /// # Errors
    ///
    /// Where the disk holds other than `size` bytes, fails to write, or names no ESP.
    pub(crate) fn finish(mut self, size: u64, credential: &[u8]) -> io::Result<()> {
        if self.position != size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("the image holds {} bytes of a disk of {size}", self.position),
            ));
        }
        self.file.set_len(size)?;
        provider::disk::stamp(&mut self.file, credential)?;
        self.file.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use locket::Hash;

    use super::*;

    fn machine(host: &str, platform: Platform) -> Machine {
        Machine {
            host: host.into(),
            platform,
            settings: BTreeMap::from([("memory".into(), "8GiB".into())]),
            image: Blob { hash: Hash([1; 32]), size: 3, media_type: "application/zstd".into() },
            credential: b"credential".to_vec(),
            addresses: Vec::new(),
            ports: Ports { tcp: vec![22], udp: Vec::new() },
        }
    }

    /// Makes the guest `host` in `directory` as the locket marked `mark` would, with its disk
    /// where `disk`.
    fn make(directory: &Path, host: &str, mark: &str, disk: bool) {
        let guest = directory.join(host);
        fs::create_dir(&guest).expect("a directory");
        let made = Made::of(&machine(host, Platform::Aarch64Linux), mark);
        fs::write(guest.join(MADE), serde_json::to_vec(&made).expect("JSON")).expect("written");
        if disk {
            fs::write(guest.join(DISK), b"disk").expect("written");
        }
    }

    // A guest is the locket's where its directory holds its disk and the locket's mark; it holds
    // no credential.
    #[test]
    fn the_lockets_guests_are_held() {
        let directory = tempfile::tempdir().expect("a directory");
        make(directory.path(), "dev", "locket home", true);
        make(directory.path(), "other", "locket work", true);
        make(directory.path(), "half", "locket home", false);
        fs::create_dir(directory.path().join("bare")).expect("a directory");
        fs::write(directory.path().join("dev.toml"), b"").expect("written");
        let held = held(directory.path(), "locket home").expect("the guests");
        let mut dev = machine("dev", Platform::Aarch64Linux);
        dev.credential.clear();
        assert_eq!(held, [dev]);
    }

    // A guest stated and not held is made, one held and not stated deleted, and one held is
    // left whatever its settings.
    #[test]
    fn a_plan_makes_and_deletes_guests() {
        let mut dev = machine("dev", Platform::Aarch64Linux);
        let old = machine("old", Platform::Aarch64Linux);
        let new = machine("new", Platform::Aarch64Linux);
        let held = vec![dev.clone(), old.clone()];
        dev.settings.clear();
        assert_eq!(
            plan(vec![dev, new.clone()], held),
            Ok(vec![Change::Create(new), Change::Delete(old)])
        );
        assert!(plan(vec![machine("pc", Platform::X86_64Linux)], Vec::new()).is_err());
    }

    // A disk's runs of zeros are holes, and a disk of other than its stated size is refused.
    #[test]
    fn a_disk_is_written_in_order() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join(PART);
        let mut disk = Disk::create(&path).expect("a disk");
        disk.write(&[0; 4]).expect("written");
        disk.write(b"ab").expect("written");
        disk.write(&[0; 2]).expect("written");
        disk.file.set_len(8).expect("its size");
        let mut written = Vec::new();
        File::open(&path).expect("the disk").read_to_end(&mut written).expect("read");
        assert_eq!(written, b"\0\0\0\0ab\0\0");
        let refused = disk.finish(9, b"credential").expect_err("a short disk");
        assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
    }
}
