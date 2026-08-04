//! Disk assembly: a GPT disk carrying this host's UKI, the credential that
//! gives it its identity, and the closure the UKI names — what a host with no
//! log to read bootstraps from. Written to a device for metal, uploaded as an
//! image for cloud; from the machine's side there is no difference. The layout
//! of the disk is [`protocol::Layout`], read here and by the module that
//! mounts the pool and grows it on first boot.

mod disk;
mod encrypted;
mod esp;
mod name;
mod pool;

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use protocol::{Credential, ESP, Layout, POOL, Partition};

pub use name::Digest;

/// What a disk is assembled from.
pub struct Parts<'a> {
    /// The UKI nix built for this host: its cmdline names this host's own
    /// toplevel, so the kernel, the initrd and the closure to boot into are one
    /// signed image and the disk carries the host it was built for.
    pub uki: &'a Path,
    /// This host's identity: the seed every key is minted from, and the log
    /// endpoints it bootstraps with. The UKI beside it in the ESP is this
    /// host's too; the pairing is what makes the disk this specific host.
    pub credential: &'a Credential,
    /// A pool filesystem holding the closure the UKI names, so the host can
    /// converge before its cluster can serve it. It arrives whole from the
    /// build that realised that closure.
    pub pool: Option<&'a Path>,
}

/// An assembled disk: the artifact, and the name its host and its bytes give
/// it — see [`Digest::name`].
#[derive(Debug)]
pub struct Image {
    pub path: PathBuf,
    pub digest: Digest,
    /// What this image is called wherever it is stored.
    pub name: String,
}

/// Assemble `parts` into a disk at `out`, shaped by `layout`.
pub fn assemble(layout: &Layout, parts: &Parts<'_>, out: &Path) -> Result<Image> {
    let sized = sizes(layout, parts)?;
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
                parts.pool.expect("a pool is placed only when there is one"),
                &mut region,
            )?,
            other => unreachable!("{other} was sized and then not written"),
        }
    }

    let host = format!("{}/{}", parts.credential.cluster, parts.credential.host);
    disk::table(&file, &host, &placed)?;
    file.sync_all()
        .with_context(|| format!("flushing {}", out.display()))?;

    let digest = Digest::of(out)?;
    Ok(Image {
        path: out.to_path_buf(),
        name: digest.name(
            parts.credential.cluster.as_str(),
            parts.credential.host.as_str(),
        )?,
        digest,
    })
}

/// How much of the disk each of the layout's partitions takes, in the order
/// the layout declares them. A partition with nothing to carry is left out
/// entirely: the machine's first boot instantiates it from the same layout.
fn sizes<'a>(layout: &'a Layout, parts: &Parts<'_>) -> Result<Vec<(&'a Partition, u64)>> {
    let mut sized = Vec::new();
    for section in layout.partitions.values() {
        let size = match section.label.as_str() {
            ESP => Some(esp::size(section)?),
            POOL => parts
                .pool
                .map(|path| pool::size(path, &section.format))
                .transpose()?,
            other => bail!(
                "the layout declares a partition `{other}`; assembly writes `{ESP}` and `{POOL}` \
                 only — drop it from the layout"
            ),
        };
        sized.extend(size.map(|size| (section, size)));
    }
    if parts.pool.is_some() && !sized.iter().any(|(section, _)| section.label == POOL) {
        bail!(
            "a closure was handed over and the layout declares no `{POOL}` partition to carry it \
             — add one to the layout, or build without --with-closure"
        );
    }
    Ok(sized)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs::{self, File};
    use std::io::{Read as _, Seek as _, SeekFrom};
    use std::os::unix::fs::PermissionsExt;

    use gpt::partition_types;
    use identity::{Host, Seed};

    use super::*;

    const SECTOR: u64 = 512;

    fn credential(host: &str) -> Credential {
        Credential {
            seed: Seed::<Host>::from_bytes([7; 32]),
            cluster: "dev".parse().unwrap(),
            host: host.parse().unwrap(),
            log: vec![iroh_base::SecretKey::from_bytes(&[1; 32]).public()],
        }
    }

    /// A UKI is a PE binary; these are its first bytes and a payload that
    /// stands in for the kernel, the initrd and the store behind them.
    fn uki(dir: &Path, machine: u16) -> PathBuf {
        uki_of(dir, machine, 1 << 20)
    }

    fn uki_of(dir: &Path, machine: u16, payload: usize) -> PathBuf {
        let mut bytes = vec![0u8; 64];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&64u32.to_le_bytes());
        bytes.extend_from_slice(b"PE\0\0");
        bytes.extend_from_slice(&machine.to_le_bytes());
        bytes.extend(std::iter::repeat_n(0xab, payload));
        let path = dir.join("uki.efi");
        fs::write(&path, &bytes).unwrap();
        path
    }

    /// A pool filesystem as the build that realised a closure hands it over.
    fn pool(dir: &Path) -> PathBuf {
        let mut bytes = vec![0u8; 4 << 20];
        bytes[0x438..0x43a].copy_from_slice(&[0x53, 0xef]);
        bytes[1 << 20] = 0xcd;
        let path = dir.join("pool.img");
        fs::write(&path, &bytes).unwrap();
        path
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

    fn at(image: &Path, start: u64, len: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; len];
        let mut file = File::open(image).unwrap();
        file.seek(SeekFrom::Start(start)).unwrap();
        file.read_exact(&mut bytes).unwrap();
        bytes
    }

    /// The layout is the agreement: what assembly writes is what the module
    /// that mounts `/pool` and grows it on first boot expects to find, down
    /// to the labels it mounts by.
    #[test]
    fn the_disk_is_the_layout() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        let layout = Layout::declared();
        assemble(
            &layout,
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                pool: Some(&pool(dir.path())),
            },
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

        let esp = layout.partition(ESP).unwrap();
        let size = |part: &gpt::partition::Partition| (part.last_lba - part.first_lba + 1) * SECTOR;
        assert_eq!(
            size(&table[0]),
            disk::bytes(esp.size_min_bytes.as_deref().unwrap()).unwrap()
        );
        assert!(size(&table[1]) >= 4 << 20);
        assert!(table[1].first_lba * SECTOR >= (table[0].last_lba + 1) * SECTOR);
        for part in &table {
            assert_eq!(part.first_lba * SECTOR % (1 << 20), 0, "{part:?}");
        }
    }

    /// The two files a machine is: a UKI that is every host's, and a
    /// credential that is one host's, at the path systemd-stub reads on every
    /// boot. `tests/belmont.cred` is that second file for this host and
    /// `tests/belmont` what a boot lays under it, held here byte for byte
    /// because they are the pair the flake's credential check puts through
    /// systemd's own reader.
    #[test]
    fn the_esp_carries_the_uki_and_the_credential() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        let uki = uki(dir.path(), 0x8664);
        assemble(
            &Layout::declared(),
            &Parts {
                uki: &uki,
                credential: &credential("dev-3"),
                pool: None,
            },
            &out,
        )
        .unwrap();

        assert_eq!(
            in_esp(&out, "EFI/BOOT/BOOTX64.EFI"),
            fs::read(&uki).unwrap()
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

    #[test]
    fn an_aarch64_uki_boots_under_its_own_name() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        let uki = uki(dir.path(), 0xaa64);
        assemble(
            &Layout::declared(),
            &Parts {
                uki: &uki,
                credential: &credential("dev-3"),
                pool: None,
            },
            &out,
        )
        .unwrap();
        assert_eq!(
            in_esp(&out, "EFI/BOOT/BOOTAA64.EFI"),
            fs::read(&uki).unwrap()
        );
    }

    /// The pool is placed as it arrived: assembly hands the closure through
    /// and rewrites none of it.
    #[test]
    fn the_pool_is_the_filesystem_it_was_handed() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        let pool = pool(dir.path());
        assemble(
            &Layout::declared(),
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                pool: Some(&pool),
            },
            &out,
        )
        .unwrap();

        let part = &table(&out)[1];
        let start = part.first_lba * SECTOR;
        assert_eq!(
            at(&out, start, 4 << 20),
            fs::read(&pool).unwrap(),
            "the pool partition holds bytes assembly did not receive"
        );
    }

    /// Without a closure the disk is the boot files alone; the pool is the
    /// one repart instantiates from the same layout at first boot.
    #[test]
    fn a_host_that_converges_from_the_log_carries_no_pool() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        assemble(
            &Layout::declared(),
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                pool: None,
            },
            &out,
        )
        .unwrap();
        assert_eq!(
            table(&out)
                .iter()
                .map(|part| &part.name)
                .collect::<Vec<_>>(),
            [ESP]
        );
    }

    /// The property a content-addressed name rests on: nothing about an image
    /// varies but its parts.
    #[test]
    fn one_host_assembles_to_one_image() {
        let dir = tempfile::tempdir().unwrap();
        let uki = uki(dir.path(), 0x8664);
        let assemble_for = |host: &str, out: &str| {
            let out = dir.path().join(out);
            assemble(
                &Layout::declared(),
                &Parts {
                    uki: &uki,
                    credential: &credential(host),
                    pool: None,
                },
                &out,
            )
            .unwrap()
        };

        let once = assemble_for("dev-3", "once.raw");
        let again = assemble_for("dev-3", "again.raw");
        let other = assemble_for("dev-4", "other.raw");
        assert_eq!(once.digest, again.digest);
        assert_eq!(once.name, again.name);
        assert_ne!(once.digest, other.digest);
        assert!(once.name.starts_with("belmont-dev-dev-3-"), "{}", once.name);
        assert!(
            other.name.starts_with("belmont-dev-dev-4-"),
            "{}",
            other.name
        );
    }

    /// The disk carries the host's seed, so it is the operator's file from
    /// the moment it exists.
    #[test]
    fn an_image_is_the_operators_alone() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("disk.raw");
        assemble(
            &Layout::declared(),
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                pool: None,
            },
            &out,
        )
        .unwrap();
        assert_eq!(
            fs::metadata(&out).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    /// A partition assembly has nothing to put in is a partition the machine
    /// mounts empty: refused here rather than discovered at first boot.
    #[test]
    fn a_partition_nothing_fills_is_refused() {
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
        let err = assemble(
            &layout,
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                pool: None,
            },
            &dir.path().join("disk.raw"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("`swap`"), "{err}");
    }

    /// A layout that fixes no ESP size is a disk assembly would have to guess
    /// the partition sizes of.
    #[test]
    fn an_unsized_esp_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut layout = Layout {
            partitions: BTreeMap::new(),
        };
        let mut esp = Layout::declared().partition(ESP).unwrap().clone();
        esp.size_min_bytes = None;
        layout.partitions.insert("10-esp".into(), esp);
        let err = format!(
            "{:#}",
            assemble(
                &layout,
                &Parts {
                    uki: &uki(dir.path(), 0x8664),
                    credential: &credential("dev-3"),
                    pool: None,
                },
                &dir.path().join("disk.raw"),
            )
            .unwrap_err()
        );
        assert!(err.contains("no minimum size"), "{err}");
    }

    /// A UKI the layout's ESP has no room for is a machine that boots into
    /// half a kernel: refused where it is written.
    #[test]
    fn a_uki_the_esp_has_no_room_for_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut layout = Layout::declared();
        layout.partitions.retain(|_, section| section.label == ESP);
        for section in layout.partitions.values_mut() {
            section.size_min_bytes = Some("64M".into());
        }
        let err = format!(
            "{:#}",
            assemble(
                &layout,
                &Parts {
                    uki: &uki_of(dir.path(), 0x8664, 65 << 20),
                    credential: &credential("dev-3"),
                    pool: None,
                },
                &dir.path().join("disk.raw"),
            )
            .unwrap_err()
        );
        assert!(err.contains("into the esp"), "{err}");
    }

    /// A closure with nowhere to go is a genesis image that quietly is not
    /// one: the machine boots and waits for a log that cannot be there.
    #[test]
    fn a_closure_with_no_pool_to_carry_it_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut layout = Layout::declared();
        layout.partitions.retain(|_, section| section.label == ESP);
        let err = assemble(
            &layout,
            &Parts {
                uki: &uki(dir.path(), 0x8664),
                credential: &credential("dev-3"),
                pool: Some(&pool(dir.path())),
            },
            &dir.path().join("disk.raw"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("no `pool`"), "{err}");
    }
}
