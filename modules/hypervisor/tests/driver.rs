//! The driver over a fake hypervisor: a directory of guests and a program that answers
//! `connect`.

use std::fs::{self, File};
use std::io::Read as _;
use std::ops::Range;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use hypervisor::{Error, Hypervisor};
use identity::{Credential, Names, Root, Seed};
use nix::Platform;
use provider::{Driver as _, Host, Image, Requirements, Table};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// A fake Mac `laptop`: its guests' directory, and its hypervisor's program, which answers
/// `connect <file of dev>` as a guest's sshd would, its banner first, and fails otherwise.
struct Mac {
    dir: tempfile::TempDir,
}

impl Mac {
    fn new() -> Mac {
        let dir = tempfile::tempdir().expect("a directory");
        fs::create_dir(dir.path().join("guests")).expect("the guests' directory");
        let mac = Mac { dir };
        let file = mac.guests().join("dev.toml");
        let script = format!(
            "#!/bin/sh\ntest \"$1 $2\" = \"connect {}\" || exit 1\nprintf SSH-2.0\ncat\n",
            file.display()
        );
        for (program, script) in [
            (mac.program(), script),
            (mac.silent(), "#!/bin/sh\nexit 1\n".to_owned()),
        ] {
            fs::write(&program, script).expect("the program");
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("executable");
        }
        mac
    }

    /// A hypervisor that ends before the guest answers, as for a guest that does not run.
    fn silent(&self) -> PathBuf {
        self.dir.path().join("silent")
    }

    fn guests(&self) -> PathBuf {
        self.dir.path().join("guests")
    }

    fn program(&self) -> PathBuf {
        self.dir.path().join("hypervisor")
    }

    /// The driver on this Mac, as macOS names it.
    fn driver(&self) -> Hypervisor {
        Hypervisor::on("Laptop.local", self.guests(), self.program())
    }

    /// A raw GPT disk whose ESP is an empty FAT volume, as a built image is, and the ESP's bytes.
    fn image(&self) -> (Image, Range<u64>) {
        let path = self.dir.path().join("image.raw");
        let mut file = File::create_new(&path).expect("the image");
        file.set_len(8 << 20).expect("its size");
        let sectors = u32::try_from((8 << 20) / 512 - 1).expect("a sector count");
        gpt::mbr::ProtectiveMBR::with_lb_size(sectors)
            .overwrite_lba0(&mut file)
            .expect("the protective MBR");
        let mut disk = gpt::GptConfig::new()
            .writable(true)
            .create_from_device(file, None)
            .expect("a partition table");
        let id = disk
            .add_partition("esp", 4 << 20, gpt::partition_types::EFI, 0, None)
            .expect("the ESP");
        let esp = disk.partitions()[&id].clone();
        let size = *disk.logical_block_size();
        let mut file = disk.write().expect("the table");
        let start = esp.bytes_start(size).expect("its start");
        let end = start + esp.bytes_len(size).expect("its length");
        let volume = fscommon::StreamSlice::new(&mut file, start, end).expect("the ESP's bytes");
        fatfs::format_volume(volume, fatfs::FormatVolumeOptions::new()).expect("FAT");
        let system = Platform::Aarch64Linux;
        (Image { path, system }, start..end)
    }
}

/// The guest `dev` of `laptop`.
fn guest() -> Host {
    let machine = r#"hypervisor = { host = "laptop", memory = "12GiB", disk = "64GiB" }"#;
    let table: toml::Table = toml::from_str(machine).expect("a table");
    let name: identity::Name = "dev".parse().expect("a name");
    Host {
        id: Seed::<Root>::generate().child(&name).child(&name).id(),
        name,
        system: Platform::Aarch64Linux,
        machine: Some(Table::try_from(table).expect("one kind")),
        requirements: Requirements::default(),
        public_keys: std::collections::BTreeMap::new(),
    }
}

fn credential() -> Credential<identity::Host> {
    let names = Names {
        locket: "home".parse().expect("a name"),
        host: "dev".parse().expect("a name"),
    };
    Credential::new(&Seed::<Root>::generate(), names, None)
}

/// The file named `locket` at the root of the FAT volume at `esp` of the disk at `path`, if any.
fn credential_on(path: &Path, esp: &Range<u64>) -> Option<Vec<u8>> {
    let file = File::open(path).expect("the disk");
    let volume = fscommon::StreamSlice::new(file, esp.start, esp.end).expect("the ESP's bytes");
    let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new()).expect("FAT");
    let mut file = fat.root_dir().open_file("locket").ok()?;
    let mut held = Vec::new();
    file.read_to_end(&mut held).expect("its bytes");
    Some(held)
}

// A guest that is absent is created: its disk is the image with the credential on its ESP,
// readable by its owner alone, in a directory of its own. One that exists is observed, with what
// its Mac's file of it holds that differs from its table, and creating it again leaves its disk.
#[tokio::test]
async fn an_absent_guest_is_created_and_an_existing_one_left() {
    let (mac, dev, credential) = (Mac::new(), guest(), credential());
    let driver = mac.driver();
    assert_eq!(driver.observe(&dev).await.expect("an observation"), None);

    let (image, esp) = mac.image();
    let created = driver.create(&dev, &image, &credential).await;
    assert_eq!(created.expect("the guest").id, "dev");
    let disk = mac.guests().join("dev/disk.raw");
    let held = || credential_on(&disk, &esp);
    assert_eq!(held().as_deref(), Some(&**credential.to_bytes()));
    assert_eq!(credential_on(&image.path, &esp), None);
    let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(
        (mode(&disk), mode(&mac.guests().join("dev"))),
        (0o600, 0o700)
    );

    let file = "name = \"dev\"\nmemory = \"8GiB\"\ndisk_size = \"64GiB\"\ndisplays = 1\n";
    fs::write(mac.guests().join("dev.toml"), file).expect("the file");
    let observed = driver.observe(&dev).await.expect("an observation");
    assert_eq!(
        observed.expect("the guest").differences,
        ["memory: 8GiB -> 12GiB"]
    );
    let again = driver.create(&dev, &image, &self::credential()).await;
    assert!(matches!(refusal(again), Error::Io { .. }));
    assert_eq!(held().as_deref(), Some(&**credential.to_bytes()));
}

// The guest is reached through its hypervisor, its first byte kept; a hypervisor that ends
// before answering leaves it unavailable, and a guest of another Mac is reached on the locket's
// network alone.
#[tokio::test]
async fn a_guest_is_reached_through_its_hypervisor() {
    let mac = Mac::new();
    let mut stream = mac.driver().reach(&guest()).await.expect("a stream");
    stream.write_all(b" and host").await.expect("a write");
    let mut read = [0; 16];
    stream.read_exact(&mut read).await.expect("the answer");
    assert_eq!(&read, b"SSH-2.0 and host");

    for program in [mac.silent(), mac.dir.path().join("absent")] {
        let reached = Hypervisor::on("laptop", mac.guests(), program)
            .reach(&guest())
            .await;
        assert!(
            matches!(reached, Err(error @ provider::Error::Unavailable { .. }) if error.is_transient())
        );
    }
    let elsewhere = Hypervisor::on("dev", mac.guests(), mac.program());
    let unreachable = |result| matches!(result, Err(provider::Error::Unreachable { .. }));
    assert!(unreachable(elsewhere.reach(&guest()).await.map(drop)));
    assert!(unreachable(elsewhere.observe(&guest()).await.map(drop)));
}

/// The source of a refusal, as this crate's error.
fn refusal<T>(result: provider::Result<T>) -> Error {
    match result {
        Err(provider::Error::Refused { source, .. }) => {
            *source.downcast().expect("the driver's error")
        }
        _ => panic!("expected a refusal"),
    }
}

// A guest of another platform, and a create off the guest's Mac, are refused before anything is
// written.
#[tokio::test]
async fn a_guest_out_of_its_grammar_or_off_its_mac_is_refused() {
    let mac = Mac::new();
    let driver = mac.driver();
    let x86 = Host {
        system: Platform::X86_64Linux,
        ..guest()
    };
    assert!(matches!(
        refusal(driver.observe(&x86).await),
        Error::System { .. }
    ));

    let elsewhere = Hypervisor::on("dev", mac.guests(), mac.program());
    let created = elsewhere
        .create(&guest(), &mac.image().0, &credential())
        .await;
    assert!(matches!(refusal(created), Error::Elsewhere { mac } if mac.as_str() == "laptop"));
    assert!(!mac.guests().join("dev").exists());
}
