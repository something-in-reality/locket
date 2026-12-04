//! The driver over a fake hypervisor: a directory of guests and a program that answers
//! `connect`.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read as _;
use std::ops::Range;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use hypervisor::{Error, Hypervisor};
use identity::{Credential, Names, Root, Seed};
use nix::Platform;
use provider::{
    Action, Boot, Change, Driver as _, Host, Image, Outcome, Required, Requirement, Requirements,
    Table,
};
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

    /// A disk image whose ESP is an empty FAT volume, as a built image is.
    fn image(&self) -> Image {
        let path = self.dir.path().join("image.raw");
        let mut file = File::create_new(&path).expect("the image");
        file.set_len(8 << 20).expect("its size");
        let esp = (1 << 20)..(5 << 20);
        let volume = fscommon::StreamSlice::new(&mut file, esp.start, esp.end).expect("the ESP");
        fatfs::format_volume(volume, fatfs::FormatVolumeOptions::new()).expect("FAT");
        let system = Platform::Aarch64Linux;
        Image { path, system, esp }
    }
}

/// The guest `dev` of `laptop`.
fn guest() -> Host {
    let machine = r#"hypervisor = { host = "laptop", memory = "12GiB", disk = "64GiB", nested-virtualization = true }"#;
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

/// What the locket `home` of `hosts` requires.
fn required(hosts: impl IntoIterator<Item = Host>) -> Required {
    let name: identity::Name = "home".parse().expect("a name");
    Required {
        locket: provider::Locket {
            id: Seed::<Root>::generate().child(&name).id(),
            name,
        },
        requirements: Requirements::default(),
        hosts: hosts
            .into_iter()
            .map(|host| (host.name.clone(), host))
            .collect(),
    }
}

/// The creation of guest `dev`.
fn create() -> Change {
    Change {
        action: Action::Create,
        object: String::from("hypervisor/laptop/guest/dev"),
        differences: Vec::new(),
    }
}

fn credential() -> Credential<identity::Host> {
    let names = Names {
        locket: "home".parse().expect("a name"),
        host: "dev".parse().expect("a name"),
    };
    Credential::new(&Seed::<Root>::generate(), names, &[], None)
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
// readable by its owner alone, in a directory of its own. One that exists is planned unchanged,
// noting what its Mac's file of it holds that differs from its table, and creating it again
// leaves its disk.
#[tokio::test]
async fn an_absent_guest_is_created_and_an_existing_one_left() {
    let (mac, dev, credential) = (Mac::new(), guest(), credential());
    let driver = mac.driver();
    let required = required([dev]);
    let planned = driver.plan(&required).await.expect("a plan");
    assert_eq!(
        planned.changes.into_iter().collect::<Vec<_>>(),
        [("dev".parse().expect("a name"), create())]
    );

    let image = mac.image();
    let boot = Boot {
        image: &image,
        credential: &credential,
    };
    let name = "dev".parse().expect("a name");
    let created = driver.apply(&required, &name, &create(), Some(boot)).await;
    assert!(matches!(created.expect("the guest"), Outcome::Done(Some(id)) if id == "dev"));
    let disk = mac.guests().join("dev/disk.raw");
    let held = || credential_on(&disk, &image.esp);
    assert_eq!(held().as_deref(), Some(&**credential.to_bytes()));
    assert_eq!(credential_on(&image.path, &image.esp), None);
    let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(
        (mode(&disk), mode(&mac.guests().join("dev"))),
        (0o600, 0o700)
    );

    let file = "name = \"dev\"\nmemory = \"8GiB\"\ndisk_size = \"64GiB\"\ndisplays = 1\n";
    fs::write(mac.guests().join("dev.toml"), file).expect("the file");
    let planned = driver.plan(&required).await.expect("a plan");
    assert!(planned.changes.is_empty());
    assert_eq!(
        planned.notes,
        [
            "guest `dev` differs from its table until its Mac's system writes its file: \
          memory: 8GiB -> 12GiB, nested-virtualization: false -> true"
        ]
    );
    let other = self::credential();
    let boot = Boot {
        image: &image,
        credential: &other,
    };
    let again = driver.apply(&required, &name, &create(), Some(boot)).await;
    assert!(matches!(again.expect("an outcome"), Outcome::Left(_)));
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
    let planned = elsewhere.plan(&required([guest()])).await.expect("a plan");
    assert!(planned.changes.is_empty());
    assert_eq!(
        planned.notes,
        ["guest `dev` is planned on its Mac `laptop`"]
    );
}

// A plan satisfies the ports of each guest, on its Mac or planned on another, and of no other
// host.
#[tokio::test]
async fn a_plan_satisfies_the_ports_of_each_guest_alone() {
    let mac = Mac::new();
    let laptop = Host {
        name: "laptop".parse().expect("a name"),
        machine: None,
        ..guest()
    };
    let required = required([guest(), laptop]);
    let dev = "dev".parse().expect("a name");
    let ports = BTreeSet::from([Requirement::Ports { host: dev }]);
    let elsewhere = Hypervisor::on("dev", mac.guests(), mac.program());
    for driver in [mac.driver(), elsewhere] {
        let planned = driver.plan(&required).await.expect("a plan");
        assert_eq!(planned.satisfies, ports);
    }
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

// A guest of another platform, and a creation off the guest's Mac, are refused before anything
// is written.
#[tokio::test]
async fn a_guest_out_of_its_grammar_or_off_its_mac_is_refused() {
    let mac = Mac::new();
    let driver = mac.driver();
    let x86 = Host {
        system: Platform::X86_64Linux,
        ..guest()
    };
    assert!(matches!(
        refusal(driver.plan(&required([x86])).await),
        Error::System { .. }
    ));

    let elsewhere = Hypervisor::on("dev", mac.guests(), mac.program());
    let (image, credential) = (mac.image(), credential());
    let boot = Boot {
        image: &image,
        credential: &credential,
    };
    let name = "dev".parse().expect("a name");
    let created = elsewhere
        .apply(&required([guest()]), &name, &create(), Some(boot))
        .await;
    assert!(matches!(refusal(created), Error::Elsewhere { mac } if mac.as_str() == "laptop"));
    assert!(!mac.guests().join("dev").exists());
}
