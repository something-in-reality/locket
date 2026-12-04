//! The driver over a fake hypervisor: a directory of guests and a program that answers
//! `connect`, on its Mac or reached over a fake of the locket's sessions.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read as _;
use std::ops::Range;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use hypervisor::{Error, Hypervisor};
use identity::{Credential, Name, Names, Root, Seed};
use nix::Platform;
use provider::{
    Action, Boot, Change, Child, Driver as _, Host, Image, Outcome, Required, Requirement,
    Requirements, Sessions, Stage, Table,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// The sessions of a machine other than the guest's Mac: each command run as a process in
/// `home` with [`MAC_PATH`], its streams carried as an SSH session carries them, and each host
/// asked for recorded; or, where the Mac does not answer, none.
/// The `PATH` a Mac's session gives its commands, which find `sh`, `test` and `tail` there: this
/// build's, as the test process's own may hold none.
const MAC_PATH: &str = env!("PATH");

struct Remote {
    home: PathBuf,
    answers: bool,
    asked: Mutex<Vec<Name>>,
}

impl Remote {
    fn new(home: &Path, answers: bool) -> Arc<Remote> {
        Arc::new(Remote {
            home: home.to_owned(),
            answers,
            asked: Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> Vec<Name> {
        self.asked.lock().expect("the hosts asked").clone()
    }
}

#[provider::async_trait]
impl Sessions for Remote {
    async fn spawn(&self, host: &Name, argv: &[String]) -> provider::Result<Child> {
        self.asked
            .lock()
            .expect("the hosts asked")
            .push(host.clone());
        let unavailable = |source: std::io::Error| provider::Error::Unavailable {
            what: host.to_string(),
            source: Box::new(source),
        };
        if !self.answers {
            return Err(unavailable(std::io::ErrorKind::TimedOut.into()));
        }
        let mut child = tokio::process::Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(&self.home)
            .env("PATH", MAC_PATH)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(unavailable)?;
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (mut from, mut to) = tokio::io::split(theirs);
        let mut input = child.stdin.take().expect("standard input is piped");
        let mut output = child.stdout.take().expect("standard output is piped");
        let ran = tokio::spawn(async move {
            let input = async move {
                // A command that exits before it reads its input leaves the rest unread.
                let _ = tokio::io::copy(&mut from, &mut input).await;
            };
            let output = async move {
                tokio::io::copy(&mut output, &mut to).await?;
                to.shutdown().await
            };
            let ((), output) = tokio::join!(input, output);
            output?;
            let status = child.wait().await?;
            Ok(u8::try_from(status.code().unwrap_or(255)).unwrap_or(u8::MAX))
        });
        Ok(Child {
            stdio: Box::new(ours),
            status: Box::pin(async move { ran.await.map_err(std::io::Error::other)? }),
        })
    }
}

/// A fake Mac `laptop`: its guests' directory, and its hypervisor's program, shell builtins
/// alone, which answers `connect dev` as a guest's sshd would, its banner first, then echoes a
/// line, and fails otherwise.
struct Mac {
    dir: tempfile::TempDir,
}

impl Mac {
    fn new() -> Mac {
        let dir = tempfile::tempdir().expect("a directory");
        fs::create_dir(dir.path().join("guests")).expect("the guests' directory");
        let mac = Mac { dir };
        let script = "#!/bin/sh\ntest \"$1 $2\" = \"connect dev\" || exit 1\nprintf SSH-2.0\nIFS= read -r line\nprintf '%s\\n' \"$line\"\n";
        for (program, script) in [
            (mac.program(), script),
            (mac.silent(), "#!/bin/sh\nexit 1\n"),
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

    /// The driver on this Mac, as macOS names it, with sessions of no other Mac.
    fn driver(&self) -> Hypervisor {
        let sessions = Remote::new(self.dir.path(), false);
        Hypervisor::on("Laptop.local", self.guests(), self.program(), sessions)
    }

    /// The driver on the guest `dev`, which reaches its Mac through `sessions`.
    fn elsewhere(&self, sessions: Arc<Remote>) -> Hypervisor {
        Hypervisor::on("dev", self.guests(), self.program(), sessions)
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
    let name: Name = "dev".parse().expect("a name");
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
    let name: Name = "home".parse().expect("a name");
    Required {
        locket: provider::Locket {
            id: Seed::<Root>::generate().child(&name).id(),
            name,
        },
        hosts: hosts
            .into_iter()
            .map(|host| (host.name.clone(), host))
            .collect(),
        unreported: BTreeSet::new(),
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

/// Has `driver` create guest `dev` of `required` from `image` with `credential`, and returns
/// the outcome and the stages it reported.
async fn created(
    driver: &Hypervisor,
    required: &Required,
    image: &Image,
    credential: &Credential<identity::Host>,
) -> (provider::Result<Outcome>, Vec<Stage>) {
    let boot = Boot { image, credential };
    let mut stages = Vec::new();
    let name = "dev".parse().expect("a name");
    let mut report = |stage| stages.push(stage);
    let outcome = driver
        .apply(required, &name, &create(), Some(boot), &mut report)
        .await;
    (outcome, stages)
}

// A guest that is absent is created: its disk is the image with the credential on its ESP,
// readable by its owner alone, in a directory of its own. One
// that exists is planned unchanged, noting what its Mac's file of it holds that differs from its
// table, and creating it again leaves its disk.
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
    let (outcome, _) = created(&driver, &required, &image, &credential).await;
    assert!(matches!(outcome.expect("the guest"), Outcome::Done(Some(id)) if id == "dev"));
    let disk = mac.guests().join("dev/disk.raw");
    let held = || credential_on(&disk, &image.esp);
    assert_eq!(held().as_deref(), Some(&**credential.to_bytes()));
    assert_eq!(credential_on(&image.path, &image.esp), None);
    let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(
        (mode(&disk), mode(&mac.guests().join("dev"))),
        (0o600, 0o700)
    );
    let entries = fs::read_dir(mac.guests().join("dev")).expect("the directory");
    assert_eq!(entries.count(), 1);

    let file = "name = \"dev\"\nmemory = \"8GiB\"\ndisk_size = \"64GiB\"\n";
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
    let (again, _) = created(&driver, &required, &image, &self::credential()).await;
    assert!(matches!(again.expect("an outcome"), Outcome::Left(_)));
    assert_eq!(held().as_deref(), Some(&**credential.to_bytes()));
}

// Off its Mac, a guest is planned and created through the sessions of its Mac alone, as on the
// Mac, each byte of its disk reported sent.
#[tokio::test]
async fn a_guest_is_made_from_another_machine_through_its_mac() {
    let (mac, credential) = (Mac::new(), credential());
    let sessions = Remote::new(mac.dir.path(), true);
    let driver = mac.elsewhere(sessions.clone());
    let required = required([guest()]);
    let planned = driver.plan(&required).await.expect("a plan");
    assert_eq!(planned.changes.values().collect::<Vec<_>>(), [&create()]);
    assert!(planned.notes.is_empty());

    let image = mac.image();
    let (outcome, stages) = created(&driver, &required, &image, &credential).await;
    assert!(matches!(outcome.expect("the guest"), Outcome::Done(_)));
    let disk = mac.guests().join("dev/disk.raw");
    let size = fs::metadata(&disk).expect("the disk").len();
    assert!(stages.contains(&Stage::Sent {
        sent: size,
        total: size
    }));
    assert_eq!(
        credential_on(&disk, &image.esp).as_deref(),
        Some(&**credential.to_bytes())
    );
    let laptop: Name = "laptop".parse().expect("a name");
    assert!(sessions.asked().iter().all(|host| *host == laptop));
    assert!(
        driver
            .plan(&required)
            .await
            .expect("a plan")
            .changes
            .is_empty()
    );
}

// A guest whose Mac does not answer is unavailable, which asking again may mend: the plan
// names it with the error and plans it no change.
#[tokio::test]
async fn a_guest_whose_mac_does_not_answer_is_unavailable() {
    let mac = Mac::new();
    let driver = mac.elsewhere(Remote::new(mac.dir.path(), false));
    let planned = driver.plan(&required([guest()])).await.expect("a plan");
    assert!(planned.changes.is_empty());
    let dev: Name = "dev".parse().expect("a name");
    let unavailable = planned.unavailable.get(&dev).map(|error| &**error);
    assert!(
        matches!(unavailable, Some(error @ provider::Error::Unavailable { .. }) if error.is_transient())
    );
}

// The guest is reached through its hypervisor on its Mac, from the Mac or from another machine,
// its first byte kept; a hypervisor that ends before answering, or is absent, leaves it
// unavailable.
#[tokio::test]
async fn a_guest_is_reached_through_its_hypervisor() {
    let mac = Mac::new();
    let sessions = Remote::new(mac.dir.path(), true);
    for driver in [mac.driver(), mac.elsewhere(sessions)] {
        let mut stream = driver.reach(&guest()).await.expect("a stream");
        stream.write_all(b" and host\n").await.expect("a write");
        let mut read = [0; 17];
        stream.read_exact(&mut read).await.expect("the answer");
        assert_eq!(&read, b"SSH-2.0 and host\n");
    }

    for program in [mac.silent(), mac.dir.path().join("absent")] {
        let sessions = Remote::new(mac.dir.path(), false);
        let reached = Hypervisor::on("laptop", mac.guests(), program, sessions)
            .reach(&guest())
            .await;
        assert!(
            matches!(reached, Err(error @ provider::Error::Unavailable { .. }) if error.is_transient())
        );
    }
}

// A guest's console is the end of the log the hypervisor writes of it, read on its Mac.
#[tokio::test]
async fn a_guests_console_is_the_end_of_its_log() {
    let mac = Mac::new();
    let log: String = (0..10_000).map(|line| format!("line {line}\n")).collect();
    fs::create_dir(mac.guests().join("dev")).expect("the guest's directory");
    fs::write(mac.guests().join("dev/console.log"), &log).expect("the log");
    let sessions = Remote::new(mac.dir.path(), true);
    for driver in [mac.driver(), mac.elsewhere(sessions)] {
        let console = driver.console(&guest()).await.expect("the console");
        assert_eq!(console, log[log.len() - 65536..]);
    }
}

// A plan satisfies the ports of each guest, from its Mac or from another machine, and of no
// other host.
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
    let elsewhere = mac.elsewhere(Remote::new(mac.dir.path(), true));
    for driver in [mac.driver(), elsewhere] {
        let planned = driver.plan(&required).await.expect("a plan");
        assert_eq!(planned.satisfies, ports);
    }
}

// A guest of another platform is refused before its Mac is asked anything.
#[tokio::test]
async fn a_guest_out_of_its_grammar_is_refused() {
    let mac = Mac::new();
    let sessions = Remote::new(mac.dir.path(), true);
    let x86 = Host {
        system: Platform::X86_64Linux,
        ..guest()
    };
    let planned = mac.elsewhere(sessions.clone()).plan(&required([x86])).await;
    let Err(provider::Error::Refused { source, .. }) = planned else {
        panic!("expected a refusal");
    };
    let error = source.downcast::<Error>().expect("the driver's error");
    assert!(matches!(*error, Error::System { .. }));
    assert!(sessions.asked().is_empty());
}
