//! Disk assembly: a GPT disk carrying the generic UKI, the credential that
//! gives a machine its identity, and the pool holding its closure when the
//! host bootstraps before its cluster can serve it. Written to a device for
//! metal, uploaded as an image for cloud; from the machine's side there is no
//! difference.
//!
//! The UKI is every host's and the credential is one host's: two disks of one
//! system differ in the credential, and in the pool where one is carried,
//! which is why the name below carries the UKI's address rather than the
//! whole disk's.

mod disk;
mod encrypted;
mod esp;
mod pool;
mod uki;

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use fs_err::OpenOptions;
use fs_err::os::unix::fs::OpenOptionsExt;
use protocol::Hash;
use protocol::{Credential, Label, Layout, Partition, StorePath};

use crate::error::{Error, Result};

pub use uki::Uki;

/// The prefix every image name carries, so a name is a legal identifier
/// wherever one is stored.
const PREFIX: &str = "belmont";

/// The longest a name may be: the tightest shape any store imposes, and the
/// one a GCE resource takes.
const MAX_LEN: usize = 63;

/// How much of the UKI's address the name carries.
///
/// The cluster and host already separate one machine's images from another's,
/// so this says which generic system a disk boots: 64 bits of it, with the rest
/// of the budget left to the names an operator reads.
const NAMED: usize = 8;

/// What a disk is assembled from.
#[derive(Debug)]
pub struct Parts<'a> {
    /// The generic UKI: its cmdline names the generic toplevel, and every
    /// host of its system carries these same bytes.
    pub uki: &'a Uki,
    /// This host's identity: the seed every key is minted from, and the log
    /// endpoints it bootstraps with.
    ///
    /// Every disk carries one, and no two hosts carry the same.
    pub credential: &'a Credential,
    /// The host's own closure, laid into the pool so the machine converges
    /// before its cluster can serve it.
    ///
    /// Absent, the disk is the boot files alone and first boot instantiates the
    /// pool from the layout.
    pub closure: Option<&'a StorePath>,
}

/// An assembled disk: the artifact, and the name it is stored under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    path: PathBuf,
    name: String,
}

impl Image {
    /// Assembles `parts` into a disk at `out`, shaped by `layout`.
    ///
    /// # Errors
    ///
    /// [`Error::Declared`](crate::Error::Declared) when the layout carries no
    /// partition for a part, [`Error::Realised`](crate::Error::Realised) when
    /// a part does not fit, and [`Error::Assembly`](crate::Error::Assembly)
    /// when a filesystem does not take what is written into it.
    pub async fn assemble(layout: &Layout, parts: &Parts<'_>, out: &Path) -> Result<Self> {
        let section = layout.partition(Label::Pool);
        if parts.closure.is_some() && section.is_none() {
            return Err(Error::declared(format!(
                "expected a `{}` partition to carry the closure, found none",
                Label::Pool
            )));
        }
        let prepared = match (parts.closure, section) {
            (Some(closure), Some(section)) => Some(pool::prepare(closure, section).await?),
            _ => None,
        };
        write(
            layout,
            parts,
            prepared.as_ref().map(tempfile::NamedTempFile::path),
            out,
        )?;

        Ok(Image {
            path: out.to_path_buf(),
            name: name(
                parts.uki.digest(),
                parts.credential.cluster.as_str(),
                parts.credential.host.as_str(),
            )?,
        })
    }

    /// Returns the assembled disk.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns what this image is called wherever it is stored.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Writes the disk at `out`: the layout's partitions sized to what they
/// carry, each one's region written, and the table naming them.
///
/// `pool` is the filesystem preparation made, absent for a host that
/// converges from the log.
fn write(layout: &Layout, parts: &Parts<'_>, pool: Option<&Path>, out: &Path) -> Result<()> {
    let sized = sizes(layout, pool)?;
    let (placed, total) = disk::place(&sized);

    // The disk holds the host's seed: it is the operator's file and no one
    // else's, from the moment it exists. `mode` applies only where `open`
    // creates the file, so a path that already exists is narrowed after.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(out)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.set_len(total)?;

    for part in &placed {
        let mut region = disk::Region::new(file.file(), part.start, part.size);
        match part.section.label {
            Label::Esp => esp::write(&mut region, part.section, parts.uki, parts.credential)?,
            Label::Pool => pool::write(
                pool.expect("a pool is placed only when there is one"),
                &mut region,
            )?,
        }
    }

    let host = format!("{}/{}", parts.credential.cluster, parts.credential.host);
    disk::table(&file, &host, &placed)?;
    Ok(file.sync_all()?)
}

/// Returns the name an image is stored under: the cluster and host it
/// carries the credential of, and the generic system it boots.
///
/// Two hosts of one system share the last field, which is the generic
/// property made visible.
fn name(uki: Hash, cluster: &str, host: &str) -> Result<String> {
    let name = format!(
        "{PREFIX}-{cluster}-{host}-{}",
        hex::encode(&uki.as_bytes()[..NAMED])
    );
    if name.len() > MAX_LEN {
        return Err(Error::declared(format!(
            "expected an image name of at most {MAX_LEN} characters, found {} in `{name}`",
            name.len()
        )));
    }
    Ok(name)
}

/// Returns how much of the disk each of the layout's partitions takes, in
/// the order the layout declares them.
///
/// A partition with nothing to carry is left out entirely: the machine's
/// first boot instantiates it from the same layout.
fn sizes<'a>(layout: &'a Layout, pool: Option<&Path>) -> Result<Vec<(&'a Partition, u64)>> {
    let mut sized = Vec::new();
    for section in layout.partitions.values() {
        let size = match section.label {
            Label::Esp => Some(esp::size(section)?),
            Label::Pool => pool
                .map(|path| pool::size(path, section.format))
                .transpose()?,
        };
        sized.extend(size.map(|size| (section, size)));
    }
    Ok(sized)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt;

    use fs_err::os::unix::fs::FileExt;

    use fs_err::{self as fs, File};

    use gpt::partition_types;
    use identity::{Host, Seed};

    use super::*;

    const SECTOR: u64 = 512;

    fn credential(host: &str) -> Credential {
        Credential {
            seed: Seed::<Host>::from_bytes([7; 32]),
            cluster: "dev".parse().unwrap(),
            host: host.parse().unwrap(),
            log: vec![identity::SecretKey::from_bytes(&[1; 32]).public()],
        }
    }

    // A UKI is a PE binary; these are its first bytes and a payload that
    // stands in for the kernel, the initrd and the store behind them.
    fn uki(dir: &Path, machine: u16) -> Uki {
        uki_of(dir, machine, 1 << 20)
    }

    fn uki_of(dir: &Path, machine: u16, payload: usize) -> Uki {
        let mut bytes = vec![0u8; 64];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&64u32.to_le_bytes());
        bytes.extend_from_slice(b"PE\0\0");
        bytes.extend_from_slice(&machine.to_le_bytes());
        bytes.extend(std::iter::repeat_n(0xab, payload));
        let path = dir.join(format!("{machine:#06x}-{payload}.efi"));
        fs::write(&path, &bytes).unwrap();
        Uki::read(path).unwrap()
    }

    fn table(image: &Path) -> Vec<gpt::partition::Partition> {
        gpt::GptConfig::new()
            .open(image)
            .expect("an assembled disk carries a table every reader accepts")
            .partitions()
            .values()
            .cloned()
            .collect()
    }

    // Reads a file out of the assembled ESP, the way the firmware does:
    // through the filesystem, at the path it looks for.
    fn in_esp(image: &Path, path: &str) -> Vec<u8> {
        let part = table(image)
            .into_iter()
            .find(|part| part.name == Label::Esp.as_str())
            .expect("the disk carries an esp");
        let file = File::open(image).unwrap();
        let region = disk::Region::new(
            file.file(),
            part.first_lba * SECTOR,
            (part.last_lba - part.first_lba + 1) * SECTOR,
        );
        let fs = fatfs::FileSystem::new(region, fatfs::FsOptions::new()).unwrap();
        let (dirs, name) = path.rsplit_once('/').expect("a path names a directory");
        let mut dir = fs.root_dir();
        for component in dirs.split('/') {
            dir = dir
                .open_dir(component)
                .unwrap_or_else(|_| panic!("{component} is in the esp"));
        }
        let mut bytes = Vec::new();
        dir.open_file(name)
            .unwrap_or_else(|_| panic!("{path} is in the esp"))
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    }

    // What assembly writes is what the module that mounts `/pool` and grows it
    // on first boot expects to find, down to the labels it mounts by.
    #[tokio::test]
    async fn disk_is_the_layout() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        let layout = Layout::declared();
        Image::assemble(
            &layout,
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                closure: None,
            },
            &out,
        )
        .await
        .unwrap();

        let table = table(&out);
        assert_eq!(
            table.iter().map(|part| &part.name).collect::<Vec<_>>(),
            [Label::Esp.as_str()]
        );
        assert_eq!(table[0].part_type_guid, partition_types::EFI);

        let esp = layout.partition(Label::Esp).unwrap();
        let size = |part: &gpt::partition::Partition| (part.last_lba - part.first_lba + 1) * SECTOR;
        assert_eq!(
            size(&table[0]),
            disk::bytes(esp.size_min_bytes.as_deref().unwrap()).unwrap()
        );
        for part in &table {
            assert_eq!(part.first_lba * SECTOR % (1 << 20), 0, "{part:?}");
        }
    }

    // `tests/belmont.cred` and `tests/belmont` are held byte for byte because
    // they are the pair systemd's own reader has to accept: a UKI that is every
    // host's of its system, and a credential that is one host's, at the
    // path systemd-stub reads on every boot.
    #[tokio::test]
    async fn esp_carries_the_uki_and_the_credential() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        let uki = uki(dir.path(), 0x8664);
        Image::assemble(
            &Layout::declared(),
            &Parts {
                uki: &uki,
                credential: &credential("dev-3"),
                closure: None,
            },
            &out,
        )
        .await
        .unwrap();

        assert_eq!(
            in_esp(&out, "EFI/BOOT/BOOTX64.EFI"),
            fs::read(uki.path()).unwrap()
        );

        let cred = String::from_utf8(in_esp(&out, "loader/credentials/belmont.cred")).unwrap();
        assert_eq!(cred, include_str!("../tests/belmont.cred"));

        let (name, payload) = encrypted::decrypt(&cred);
        assert_eq!(name, protocol::CREDENTIAL);
        assert_eq!(payload, include_bytes!("../tests/belmont"));

        let read = Credential::decode(&payload).unwrap();
        assert_eq!(read.cluster.as_str(), "dev");
        assert_eq!(read.host.as_str(), "dev-3");
        assert_eq!(read.seed.as_bytes(), &[7; 32]);
        assert_eq!(read.log, credential("dev-3").log);
    }

    #[tokio::test]
    async fn aarch64_uki_boots_under_its_own_name() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        let uki = uki(dir.path(), 0xaa64);
        Image::assemble(
            &Layout::declared(),
            &Parts {
                uki: &uki,
                credential: &credential("dev-3"),
                closure: None,
            },
            &out,
        )
        .await
        .unwrap();
        assert_eq!(
            in_esp(&out, "EFI/BOOT/BOOTAA64.EFI"),
            fs::read(uki.path()).unwrap()
        );
    }

    #[tokio::test]
    async fn host_that_converges_from_the_log_carries_no_pool() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        Image::assemble(
            &Layout::declared(),
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                closure: None,
            },
            &out,
        )
        .await
        .unwrap();
        assert_eq!(
            table(&out)
                .iter()
                .map(|part| &part.name)
                .collect::<Vec<_>>(),
            [Label::Esp.as_str()]
        );
    }

    #[test]
    fn bootstrap_disk_carries_the_pool_beside_the_esp() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        let prepared = pool::ext4(4 << 20);
        write(
            &Layout::declared(),
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                closure: None,
            },
            Some(prepared.path()),
            &out,
        )
        .unwrap();

        let table = table(&out);
        assert_eq!(
            table.iter().map(|part| &part.name).collect::<Vec<_>>(),
            [Label::Esp.as_str(), Label::Pool.as_str()]
        );
        assert_eq!(table[0].part_type_guid, partition_types::EFI);
        assert_eq!(table[1].part_type_guid, partition_types::LINUX_FS);
        assert_eq!(table[1].first_lba * SECTOR % (1 << 20), 0);

        let bytes = fs::read(prepared.path()).unwrap();
        let mut read = vec![0u8; bytes.len()];
        File::open(&out)
            .unwrap()
            .read_exact_at(&mut read, table[1].first_lba * SECTOR)
            .unwrap();
        assert_eq!(read, bytes);
    }

    #[tokio::test]
    async fn two_hosts_of_one_system_share_the_generic_half_of_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let uki = uki(dir.path(), 0x8664);
        let assemble_for = |host: &'static str, out: &'static str| {
            let uki = &uki;
            let path = dir.path().join(out);
            async move {
                Image::assemble(
                    &Layout::declared(),
                    &Parts {
                        uki,
                        credential: &credential(host),
                        closure: None,
                    },
                    &path,
                )
                .await
                .unwrap()
            }
        };

        let once = assemble_for("dev-3", "once.raw").await;
        let again = assemble_for("dev-3", "again.raw").await;
        let other = assemble_for("dev-4", "other.raw").await;
        assert_eq!(once.name(), again.name());
        assert_ne!(once.name(), other.name());
        assert_eq!(
            once.name().rsplit_once('-').unwrap().1,
            other.name().rsplit_once('-').unwrap().1,
            "one system, one generic half"
        );
        assert!(
            once.name().starts_with("belmont-dev-dev-3-"),
            "{}",
            once.name()
        );

        // A second system is a second UKI, and the generic half moves.
        let aarch64 = uki_of(dir.path(), 0xaa64, 1 << 20);
        let elsewhere = Image::assemble(
            &Layout::declared(),
            &Parts {
                uki: &aarch64,
                credential: &credential("dev-3"),
                closure: None,
            },
            &dir.path().join("aarch64.raw"),
        )
        .await
        .unwrap();
        assert_ne!(once.name(), elsewhere.name());
    }

    // The disk carries the host's seed, so it is the operator's file from the
    // moment it exists.
    #[tokio::test]
    async fn image_is_the_operators_alone_over_a_file_that_already_exists() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        // `mode` reaches only a file `open` creates, so the path an operator
        // already made is the one that carries a seed at whatever it was.
        fs::write(&out, b"").unwrap();
        fs::set_permissions(&out, std::fs::Permissions::from_mode(0o644)).unwrap();
        Image::assemble(
            &Layout::declared(),
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                closure: None,
            },
            &out,
        )
        .await
        .unwrap();
        assert_eq!(
            fs::metadata(&out).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[tokio::test]
    async fn image_is_the_operators_alone() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        Image::assemble(
            &Layout::declared(),
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                closure: None,
            },
            &out,
        )
        .await
        .unwrap();
        assert_eq!(
            fs::metadata(&out).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // A layout that fixes no ESP size leaves assembly guessing the partition
    // sizes.
    #[tokio::test]
    async fn unsized_esp_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut layout = Layout {
            partitions: BTreeMap::new(),
        };
        let mut esp = Layout::declared().partition(Label::Esp).unwrap().clone();
        esp.size_min_bytes = None;
        layout.partitions.insert("10-esp".into(), esp);
        let err = Image::assemble(
            &layout,
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                closure: None,
            },
            &dir.path().join("disk.raw"),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("no minimum size"), "{err}");
    }

    // A UKI the layout's ESP has no room for is a machine that boots into half
    // a kernel. It is refused where it is written.
    #[tokio::test]
    async fn uki_the_esp_has_no_room_for_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut layout = Layout::declared();
        layout
            .partitions
            .retain(|_, section| section.label == Label::Esp);
        for section in layout.partitions.values_mut() {
            section.size_min_bytes = Some("64M".into());
        }
        let err = Image::assemble(
            &layout,
            &Parts {
                uki: &uki_of(dir.path(), 0x8664, 65 << 20),
                credential: &credential("dev-3"),
                closure: None,
            },
            &dir.path().join("disk.raw"),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("into the esp"), "{err}");
    }

    // A closure with nowhere to go is a bootstrap disk that is quietly not one:
    // the machine boots and waits for a log that cannot be there.
    #[tokio::test]
    async fn closure_with_no_pool_to_carry_it_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut layout = Layout::declared();
        layout
            .partitions
            .retain(|_, section| section.label == Label::Esp);
        let closure: StorePath = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-nixos-system"
            .parse()
            .unwrap();
        let err = Image::assemble(
            &layout,
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                closure: Some(&closure),
            },
            &dir.path().join("disk.raw"),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("`pool` partition"), "{err}");
    }

    // A cluster and host wide enough to overflow the budget are refused by
    // name, rather than truncated into a name that collides.
    #[test]
    fn name_too_wide_to_store_is_refused() {
        let digest = Hash::new(b"a uki");
        let named = name(digest, "dev", "cloud-1").unwrap();
        assert!(named.starts_with("belmont-dev-cloud-1-"), "{named}");
        assert!(named.len() <= MAX_LEN, "{named}");
        assert!(
            named
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{named}"
        );
        assert!(name(digest, &"a".repeat(40), "cloud-1").is_err());
    }
}
