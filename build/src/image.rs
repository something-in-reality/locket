//! Disk assembly: a GPT disk carrying the generic UKI, the credential that
//! gives a machine its identity, and — when the host bootstraps before its
//! cluster can serve it — the pool holding its closure. Written to a device
//! for metal, uploaded as an image for cloud; from the machine's side there is
//! no difference.
//!
//! The UKI is every host's and the credential is one host's: two disks of one
//! system double differ in the credential alone, which is why the name below
//! carries the UKI's address rather than the whole disk's.

mod disk;
mod encrypted;
mod esp;
mod pool;
mod uki;

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use lock::Hash;
use protocol::{Credential, ESP, Layout, POOL, Partition};

use crate::Artifact;

pub use uki::Uki;

/// The prefix every image name carries, so a name is a legal identifier
/// wherever one is stored.
const PREFIX: &str = "belmont";

/// The widest a name may be: the tightest shape any store imposes, and the
/// one a GCE resource takes.
const WIDEST: usize = 63;

/// How much of the UKI's address the name carries. The cluster and host
/// already separate one machine's images from another's, so this says which
/// generic system a disk boots — 64 bits of it, and the rest of the budget
/// left to the names an operator reads.
const NAMED: usize = 8;

/// What a disk is assembled from.
pub struct Parts<'a> {
    /// The generic UKI: its cmdline names the generic toplevel, and every
    /// host of its system double carries these same bytes.
    pub uki: &'a Uki,
    /// This host's identity: the seed every key is minted from, and the log
    /// endpoints it bootstraps with. The one part of a disk that is this
    /// host's.
    pub credential: &'a Credential,
    /// The host's own closure, laid into the pool so the machine converges
    /// before its cluster can serve it. Absent, the disk is the boot files
    /// alone and first boot instantiates the pool from the layout.
    pub closure: Option<&'a Artifact>,
}

/// An assembled disk: the artifact, and the name it is stored under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    path: PathBuf,
    name: String,
}

impl Image {
    /// Assemble `parts` into a disk at `out`, shaped by `layout`.
    pub async fn assemble(layout: &Layout, parts: &Parts<'_>, out: &Path) -> Result<Self> {
        let section = layout.partition(POOL);
        if parts.closure.is_some() && section.is_none() {
            bail!(
                "a closure was handed over and the layout declares no `{POOL}` partition to \
                 carry it — add one to the layout, or assemble without a closure"
            );
        }
        let prepared = match (parts.closure, section) {
            (Some(closure), Some(section)) => Some(pool::prepare(closure, section).await?),
            _ => None,
        };
        write(
            layout,
            parts,
            prepared.as_ref().map(|file| file.path()),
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

    /// The assembled disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What this image is called wherever it is stored.
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Write the disk at `out`: the layout's partitions sized to what they carry,
/// each one's region written, and the table naming them. `pool` is the
/// filesystem preparation made, absent for a host that converges from the log.
fn write(layout: &Layout, parts: &Parts<'_>, pool: Option<&Path>, out: &Path) -> Result<()> {
    let sized = sizes(layout, pool)?;
    let (placed, total) = disk::place(&sized);

    // The disk holds the host's seed: it is the operator's file and no one
    // else's, from the moment it exists.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(out)
        .with_context(|| format!("creating {}", out.display()))?;
    file.set_len(total)
        .with_context(|| format!("sizing {} to {total} bytes", out.display()))?;

    for part in &placed {
        let mut region = disk::Region::new(&file, part.start, part.size);
        match part.section.label.as_str() {
            ESP => esp::write(&mut region, part.section, parts.uki, parts.credential)?,
            POOL => pool::write(
                pool.expect("a pool is placed only when there is one"),
                &mut region,
            )?,
            other => unreachable!("{other} was sized and then not written"),
        }
    }

    let host = format!("{}/{}", parts.credential.cluster, parts.credential.host);
    disk::table(&file, &host, &placed)?;
    file.sync_all()
        .with_context(|| format!("flushing {}", out.display()))
}

/// The name an image is stored under: the cluster and host it carries the
/// credential of, and the generic system it boots. Two hosts of one system
/// double share the last field, which is the generic property made visible.
fn name(uki: Hash, cluster: &str, host: &str) -> Result<String> {
    let name = format!(
        "{PREFIX}-{cluster}-{host}-{}",
        hex::encode(&uki.as_bytes()[..NAMED])
    );
    if name.len() > WIDEST {
        bail!(
            "the image would be named `{name}`, past the {WIDEST} characters a store allows — \
             shorten `{cluster}` and `{host}` in cluster.toml to {} together",
            WIDEST - (name.len() - cluster.len() - host.len())
        );
    }
    Ok(name)
}

/// How much of the disk each of the layout's partitions takes, in the order
/// the layout declares them. A partition with nothing to carry is left out
/// entirely: the machine's first boot instantiates it from the same layout.
fn sizes<'a>(layout: &'a Layout, pool: Option<&Path>) -> Result<Vec<(&'a Partition, u64)>> {
    let mut sized = Vec::new();
    for section in layout.partitions.values() {
        let size = match section.label.as_str() {
            ESP => Some(esp::size(section)?),
            POOL => pool
                .map(|path| pool::size(path, &section.format))
                .transpose()?,
            other => bail!(
                "the layout declares a partition `{other}`; assembly writes `{ESP}` and `{POOL}` \
                 only — drop it from the layout"
            ),
        };
        sized.extend(size.map(|size| (section, size)));
    }
    Ok(sized)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs::{self, File};
    use std::io::Read as _;
    use std::os::unix::fs::{FileExt, PermissionsExt};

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

    /// A UKI is a PE binary; these are its first bytes and a payload that
    /// stands in for the kernel, the initrd and the store behind them.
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

    /// Read a file out of the assembled ESP, the way the firmware does:
    /// through the filesystem, at the path it looks for.
    fn in_esp(image: &Path, path: &str) -> Vec<u8> {
        let part = table(image)
            .into_iter()
            .find(|part| part.name == ESP)
            .expect("the disk carries an esp");
        let file = File::open(image).unwrap();
        let region = disk::Region::new(
            &file,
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

    /// The layout is the agreement: what assembly writes is what the module
    /// that mounts `/pool` and grows it on first boot expects to find, down
    /// to the labels it mounts by.
    #[tokio::test]
    async fn the_disk_is_the_layout() {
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
            [ESP]
        );
        assert_eq!(table[0].part_type_guid, partition_types::EFI);

        let esp = layout.partition(ESP).unwrap();
        let size = |part: &gpt::partition::Partition| (part.last_lba - part.first_lba + 1) * SECTOR;
        assert_eq!(
            size(&table[0]),
            disk::bytes(esp.size_min_bytes.as_deref().unwrap()).unwrap()
        );
        for part in &table {
            assert_eq!(part.first_lba * SECTOR % (1 << 20), 0, "{part:?}");
        }
    }

    /// The two files a machine is: a UKI that is every host's of its system
    /// double, and a credential that is one host's, at the path systemd-stub
    /// reads on every boot. `tests/belmont.cred` is that second file for this
    /// host and `tests/belmont` what a boot lays under it, held here byte for
    /// byte because they are the pair systemd's own reader has to accept.
    #[tokio::test]
    async fn the_esp_carries_the_uki_and_the_credential() {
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
    async fn an_aarch64_uki_boots_under_its_own_name() {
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

    /// Without a closure the disk is the boot files alone; the pool is the
    /// one repart instantiates from the same layout at first boot.
    #[tokio::test]
    async fn a_host_that_converges_from_the_log_carries_no_pool() {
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
            [ESP]
        );
    }

    /// The bootstrap disk, whole: both of the layout's partitions in the
    /// table, and the prepared filesystem at the pool's own start, byte for
    /// byte. The pool arrives prepared, as preparation hands it over.
    #[test]
    fn a_bootstrap_disk_carries_the_pool_beside_the_esp() {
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
            [ESP, POOL]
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

    /// The generic property, in the name: two hosts of one system double
    /// carry one UKI, so their images differ in the credential and in the
    /// name's host field alone.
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
            "one system double, one generic half"
        );
        assert!(
            once.name().starts_with("belmont-dev-dev-3-"),
            "{}",
            once.name()
        );

        // A second system double is a second UKI, and the generic half moves.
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

    /// The disk carries the host's seed, so it is the operator's file from
    /// the moment it exists.
    #[tokio::test]
    async fn an_image_is_the_operators_alone() {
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

    /// A partition assembly has nothing to put in is a partition the machine
    /// mounts empty: refused here rather than discovered at first boot.
    #[tokio::test]
    async fn a_partition_nothing_fills_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut layout = Layout::declared();
        layout.partitions.insert(
            "30-swap".into(),
            Partition {
                r#type: "linux-generic".into(),
                format: "ext4".into(),
                label: "swap".into(),
                size_min_bytes: None,
                size_max_bytes: None,
                make_directories: Vec::new(),
            },
        );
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
        assert!(err.contains("`swap`"), "{err}");
    }

    /// A layout that fixes no ESP size is a disk assembly would have to guess
    /// the partition sizes of.
    #[tokio::test]
    async fn an_unsized_esp_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut layout = Layout {
            partitions: BTreeMap::new(),
        };
        let mut esp = Layout::declared().partition(ESP).unwrap().clone();
        esp.size_min_bytes = None;
        layout.partitions.insert("10-esp".into(), esp);
        let err = format!(
            "{:#}",
            Image::assemble(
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
        );
        assert!(err.contains("no minimum size"), "{err}");
    }

    /// A UKI the layout's ESP has no room for is a machine that boots into
    /// half a kernel: refused where it is written.
    #[tokio::test]
    async fn a_uki_the_esp_has_no_room_for_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut layout = Layout::declared();
        layout.partitions.retain(|_, section| section.label == ESP);
        for section in layout.partitions.values_mut() {
            section.size_min_bytes = Some("64M".into());
        }
        let err = format!(
            "{:#}",
            Image::assemble(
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
        );
        assert!(err.contains("into the esp"), "{err}");
    }

    /// A closure with nowhere to go is a bootstrap disk that quietly is not
    /// one: the machine boots and waits for a log that cannot be there.
    #[tokio::test]
    async fn a_closure_with_no_pool_to_carry_it_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut layout = Layout::declared();
        layout.partitions.retain(|_, section| section.label == ESP);
        let closure = Artifact::realised(PathBuf::from("/nix/store/aaa-nixos-system"));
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
        assert!(err.contains("no `pool`"), "{err}");
    }

    /// A cluster and host wide enough to overflow the budget are refused by
    /// name, rather than truncated into a name that collides.
    #[test]
    fn a_name_too_wide_to_store_is_refused() {
        let digest = Hash::of(b"a uki");
        let named = name(digest, "dev", "cloud-1").unwrap();
        assert!(named.starts_with("belmont-dev-cloud-1-"), "{named}");
        assert!(named.len() <= WIDEST, "{named}");
        assert!(
            named
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{named}"
        );
        assert!(name(digest, &"a".repeat(40), "cloud-1").is_err());
    }
}
