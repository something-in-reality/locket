//! The driver of guests: NixOS hosts in virtual machines of the hypervisor on a Mac of the locket,
//! [`Hypervisor`].
//!
//! A guest is a host whose `machine = { hypervisor = { host, memory, disk } }` names its Mac
//! ([`Guest`]). Its Mac's system runs it: the Mac's darwin module (`nix/darwin.nix`) reads each
//! guest's system through `systems` and writes the hypervisor's file of the guest, `<name>.toml`
//! in [`Hypervisor::GUESTS`], with a launchd agent that runs the guest once its disk exists. The
//! guest's NixOS module (`nix/module.nix`) imports the hypervisor's own guest module and states
//! its devices and the folders it shares with its Mac.
//!
//! The driver runs on the guest's Mac, which alone holds the guest:
//!
//! | | On the guest's Mac | Elsewhere |
//! |---|---|---|
//! | [`observe`](provider::Driver::observe) | The guest's disk, `<name>/disk.raw`, and what its file holds against the table | [`provider::Error::Unreachable`] |
//! | [`create`](provider::Driver::create) | The disk written from the image with the guest's credential on its ESP | Refused, [`Error::Elsewhere`] |
//! | [`reach`](provider::Driver::reach) | `hypervisor connect <file>`, the guest's sshd on vsock | [`provider::Error::Unreachable`] |
//!
//! A machine is the Mac whose name is the first label of its host name, as macOS appends
//! `.local`; the Mac's system sets its host name.
//!
//! # Examples
//!
//! ```
//! use hypervisor::Hypervisor;
//! use provider::Driver as _;
//!
//! let driver = Hypervisor::on("laptop.local", "/var/lib/locket/guests", "/usr/bin/false");
//! assert_eq!(driver.kind(), "hypervisor");
//! ```

mod error;
mod guest;

use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use identity::{Credential, Name};
use provider::{Driver, Host, Image, Machine, Reach, async_trait};
use serde::Deserialize;
use tokio::io::AsyncReadExt as _;

pub use error::Error;
pub use guest::{Guest, Size};

/// The file a guest's disk is in its directory, which the hypervisor boots.
const DISK: &str = "disk.raw";

/// The driver of guests on one Mac: where its guests are, the hypervisor that runs them, and the
/// Mac's host name.
#[derive(Debug, Clone)]
pub struct Hypervisor {
    mac: Option<String>,
    guests: PathBuf,
    program: PathBuf,
}

impl Hypervisor {
    /// The directory of a Mac's guests, which its system creates: each guest's own, `<name>/`,
    /// holding its disk, and the hypervisor's file of each, `<name>.toml`.
    pub const GUESTS: &'static str = "/var/lib/locket/guests";

    /// The hypervisor's program below the home of the user who runs it, where the Mac's system
    /// installs it.
    pub const PROGRAM: &'static str = "Applications/Hypervisor.app/Contents/MacOS/hypervisor";

    /// Returns the driver on this machine: on a Mac its host name, [`Hypervisor::GUESTS`] and
    /// [`Hypervisor::PROGRAM`] below the user's home; elsewhere the driver of no Mac.
    #[must_use]
    pub fn new() -> Hypervisor {
        let nodename = rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned();
        Hypervisor {
            mac: cfg!(target_os = "macos").then(|| mac(&nodename)),
            guests: PathBuf::from(Hypervisor::GUESTS),
            program: std::env::home_dir()
                .unwrap_or_default()
                .join(Hypervisor::PROGRAM),
        }
    }

    /// Returns the driver on the Mac whose host name is `nodename`, its guests in `guests`, run
    /// by the hypervisor's `program`.
    #[must_use]
    pub fn on(
        nodename: impl AsRef<str>,
        guests: impl Into<PathBuf>,
        program: impl Into<PathBuf>,
    ) -> Hypervisor {
        Hypervisor {
            mac: Some(mac(nodename.as_ref())),
            guests: guests.into(),
            program: program.into(),
        }
    }

    /// Returns the guest `host` is, made on this machine.
    ///
    /// # Errors
    ///
    /// The errors of [`Guest::try_from`]; [`Error::Elsewhere`] where this machine is not the
    /// guest's Mac.
    fn guest(&self, host: &Host) -> Result<Guest, Error> {
        let guest = Guest::try_from(host)?;
        match &self.mac {
            Some(mac) if *mac == guest.host.as_str() => Ok(guest),
            _ => Err(Error::Elsewhere { mac: guest.host }),
        }
    }

    /// Returns the guest of `host` as [`Hypervisor::guest`] does, the driver's error otherwise:
    /// a guest of another Mac is reached on the locket's network alone.
    fn here(&self, host: &Host) -> provider::Result<Guest> {
        self.guest(host).map_err(|error| match error {
            Error::Elsewhere { .. } => provider::Error::Unreachable {
                host: host.name.clone(),
            },
            error => error.of(&host.name),
        })
    }

    /// Returns the directory of guest `name`.
    fn directory(&self, name: &Name) -> PathBuf {
        self.guests.join(name.as_str())
    }

    /// Returns the hypervisor's file of guest `name`.
    fn file(&self, name: &Name) -> PathBuf {
        self.guests.join(format!("{name}.toml"))
    }

    /// Returns the machine of `guest`, named `name`: what its file holds that differs from it.
    async fn machine(&self, name: &Name, guest: &Guest) -> Result<Machine, Error> {
        let path = self.file(name);
        let held = File::read(&path).await.map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        let differences = [
            (
                "memory",
                held.memory.map(|held| held.to_string()),
                guest.memory.to_string(),
            ),
            (
                "disk",
                held.disk_size.map(|held| held.to_string()),
                guest.disk.to_string(),
            ),
            (
                "nested-virtualization",
                Some(held.nested_virtualization.to_string()),
                guest.nested_virtualization.to_string(),
            ),
        ]
        .into_iter()
        .filter(|(_, held, declared)| held.as_ref() != Some(declared))
        .map(|(field, held, declared)| {
            let held = held.as_deref().unwrap_or("none");
            format!("{field}: {held} -> {declared}")
        })
        .collect();
        Ok(Machine {
            id: name.to_string(),
            differences,
        })
    }
}

impl Default for Hypervisor {
    fn default() -> Self {
        Hypervisor::new()
    }
}

/// Returns the name of the Mac whose host name is `nodename`: its first label, lowercase, as
/// macOS appends `.local`.
fn mac(nodename: &str) -> String {
    nodename
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// What the driver reads of the hypervisor's file of a guest, which its Mac's system writes.
#[derive(Debug, Default, Deserialize)]
struct File {
    memory: Option<Size>,
    disk_size: Option<Size>,
    #[serde(default)]
    nested_virtualization: bool,
}

impl File {
    /// Reads the file at `path`; an absent file holds nothing.
    async fn read(path: &Path) -> io::Result<File> {
        let Some(text) = identity::file::optional(tokio::fs::read_to_string(path).await)? else {
            return Ok(File::default());
        };
        toml::from_str(&text).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

#[async_trait]
impl Driver for Hypervisor {
    fn kind(&self) -> &'static str {
        Guest::KIND
    }

    /// Returns the guest where its disk exists, with what its file holds that differs from its
    /// table.
    async fn observe(&self, host: &Host) -> provider::Result<Option<Machine>> {
        let guest = self.here(host)?;
        let disk = self.directory(&host.name).join(DISK);
        let exists = tokio::fs::try_exists(&disk)
            .await
            .map_err(|source| Error::Io { path: disk, source }.of(&host.name))?;
        if !exists {
            return Ok(None);
        }
        let machine = self.machine(&host.name, &guest).await;
        machine.map(Some).map_err(|error| error.of(&host.name))
    }

    /// Writes the guest's disk, `image` copied with `credential` on its ESP, in the guest's
    /// directory, created readable by its owner alone where absent. The Mac's system runs the
    /// guest once its disk exists. A disk already there is left as it is, and refused.
    async fn create(
        &self,
        host: &Host,
        image: &Image,
        credential: &Credential<identity::Host>,
    ) -> provider::Result<Machine> {
        let refused = |error: Error| error.of(&host.name);
        let guest = self.guest(host).map_err(refused)?;
        let directory = self.directory(&host.name);
        let created = tokio::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .await;
        created.map_err(|source| {
            refused(Error::Io {
                path: directory.clone(),
                source,
            })
        })?;
        let (image, credential) = (image.clone(), credential.to_bytes());
        let path = directory.join(DISK);
        tokio::task::spawn_blocking(move || {
            let credential = Credential::<identity::Host>::try_from(credential.as_slice())
                .expect("a credential reads its own encoding");
            image
                .stamp(&credential, &path)
                .map_err(|source| Error::Io { path, source })
        })
        .await
        .expect("writing the disk does not panic")
        .map_err(refused)?;
        self.machine(&host.name, &guest).await.map_err(refused)
    }

    /// Returns `hypervisor connect <file>`'s standard streams, joined to the guest's sshd on
    /// vsock, once the guest answers with its first byte.
    async fn reach(&self, host: &Host) -> provider::Result<Reach> {
        self.here(host)?;
        let connect = |source| {
            Error::Connect {
                program: self.program.clone(),
                source,
            }
            .of(&host.name)
        };
        let mut child = tokio::process::Command::new(&self.program)
            .arg("connect")
            .arg(self.file(&host.name))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(connect)?;
        let input = child.stdin.take().expect("standard input is piped");
        let mut output = child.stdout.take().expect("standard output is piped");
        let mut first = [0; 1];
        match output.read(&mut first).await {
            Ok(1) => Ok(Box::new(tokio::io::join(
                Cursor::new(first).chain(output),
                input,
            ))),
            Ok(_) => Err(connect(io::ErrorKind::UnexpectedEof.into())),
            Err(source) => Err(connect(source)),
        }
    }
}
