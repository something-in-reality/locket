//! A Mac's guest as the hypervisor's own files state it: its file, `<host>.toml` in the guests'
//! directory, and its directory, `<host>/`, which holds its disk ([`DISK`]), the volume of its
//! credential ([`VOLUME`]) and the locket's owner text ([`OWNER`]).
//!
//! A guest's file is written from the [`Guest`] its machine states, in the hypervisor's grammar:
//! its name, the host; its directory; its memory and its disk's size; the Mac's home shared and
//! sound out and in, which every guest has; and the credential's volume as a read-only USB disk.
//! A guest as held is the [`Guest`] its file states, so a guest stated and the file written of it
//! are one state.

use std::str::FromStr;

use bytesize::ByteSize;
use locket::schema::Name;
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::machine::{Guest, KIND, Machine, Platform, Ports};
use locket::schema::{Error, Result};
use provider::Held;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The file of a guest's disk in its directory, which the Mac's hypervisor boots.
pub(crate) const DISK: &str = "disk.raw";

/// The file of the volume of a guest's credential in its directory.
pub(crate) const VOLUME: &str = "credential.img";

/// The file of the locket's owner text in a guest's directory.
pub(crate) const OWNER: &str = "owner";

/// The suffix of a file written beside its place, renamed there once whole.
pub(crate) const PART: &str = ".part";

/// A guest's files in the guests' directory, as they were read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// The guest's host.
    pub(crate) host: String,
    /// What its file holds, where it is there.
    pub(crate) file: Option<String>,
    /// What its directory's [`OWNER`] holds, where it is there.
    pub(crate) owner: Option<String>,
    /// Whether its directory holds a [`DISK`].
    pub(crate) disk: bool,
}

/// A guest's file, in the hypervisor's grammar: each key the locket writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    /// The guest's name: its host.
    name: String,
    /// Its directory, in the guests' directory.
    directory: String,
    /// Its memory.
    memory: Size,
    /// Its disk's size.
    disk_size: Size,
    /// Whether the Mac's home is shared with it.
    home: bool,
    /// Its sound.
    sound: Sound,
    /// Its USB disks: the credential's volume.
    usb: Vec<Usb>,
}

/// A guest's sound, in the hypervisor's grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sound {
    /// Whether it plays to the Mac's output.
    output: bool,
    /// Whether it hears the Mac's input.
    input: bool,
}

/// A guest's USB disk, in the hypervisor's grammar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Usb {
    /// The disk's image.
    image: String,
    /// Whether the guest only reads it.
    read_only: bool,
}

/// A size in bytes, in the hypervisor's grammar: a whole number and the largest binary unit that
/// divides it, `16GiB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Size(u64);

impl std::fmt::Display for Size {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const UNITS: [(&str, u64); 5] = [
            ("TiB", 1 << 40),
            ("GiB", 1 << 30),
            ("MiB", 1 << 20),
            ("KiB", 1 << 10),
            ("B", 1),
        ];
        let (name, unit) = (UNITS.iter())
            .find(|(_, unit)| self.0 != 0 && self.0.is_multiple_of(*unit))
            .unwrap_or(&("B", 1));
        write!(f, "{}{name}", self.0 / unit)
    }
}

impl Serialize for Size {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Size {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Size, D::Error> {
        let text = String::deserialize(deserializer)?;
        let size = ByteSize::from_str(&text).map_err(serde::de::Error::custom)?;
        Ok(Size(size.as_u64()))
    }
}

/// Returns the file name of `host`'s guest file in the guests' directory: `<host>.toml`.
pub(crate) fn file_name(host: &str) -> String {
    format!("{host}.toml")
}

/// Returns the host whose guest file or directory is the entry `entry` of the guests' directory:
/// `<host>.toml` or `<host>`, where `host` is a host's name.
pub(crate) fn host_of(entry: &str, directory: bool) -> Option<String> {
    let host = if directory {
        entry
    } else {
        entry.strip_suffix(".toml")?
    };
    host.parse::<Name>().is_ok().then(|| host.to_owned())
}

/// Returns the guest `machine` states.
///
/// # Errors
///
/// [`Error::Reject`] where its settings are no [`Guest`].
fn guest(machine: &Machine) -> Result<Guest> {
    provider::table(&format!("guest `{}`", machine.host), &machine.settings)
}

/// Returns `machine`'s guest file, in the guests' directory `guests`: its name, its directory,
/// its memory and disk, the home shared, sound out and in, and its credential's volume.
///
/// # Errors
///
/// [`Error::Reject`] where its host is no host's name, its platform is other than
/// `aarch64-linux`, or its settings are no [`Guest`].
pub(crate) fn file(machine: &Machine, guests: &str) -> Result<String> {
    let host = &machine.host;
    let refused = |why: &str| Err(Error::Reject(format!("guest `{host}` {why}")));
    if host.parse::<Name>().is_err() {
        return refused("is named by no host's name");
    }
    if machine.platform != Platform::Aarch64Linux {
        return refused("is not `aarch64-linux`, the one platform of a Mac's guests");
    }
    let guest = guest(machine)?;
    let directory = format!("{guests}/{host}");
    let file = File {
        name: host.clone(),
        memory: Size(guest.memory),
        disk_size: Size(guest.disk),
        home: true,
        sound: Sound {
            output: true,
            input: true,
        },
        usb: vec![Usb {
            image: format!("{directory}/{VOLUME}"),
            read_only: true,
        }],
        directory,
    };
    Ok(toml::to_string(&file).expect("a guest's file writes as TOML"))
}

/// Returns the settings of the guest the file `text` states: its [`Guest`], as a machine's
/// settings hold it; the text as it is where it is no file the locket writes.
pub(crate) fn settings(text: &str) -> String {
    match toml::from_str::<File>(text) {
        Ok(file) => provider::written(&Guest {
            memory: file.memory.0,
            disk: file.disk_size.0,
        }),
        Err(_) => text.to_owned(),
    }
}

/// Returns the guest of `host` whose settings are `settings`, as the Mac holds it.
pub(crate) fn machine(host: String, settings: String) -> Machine {
    Machine {
        host,
        platform: Platform::Aarch64Linux,
        settings,
        credential: Vec::new(),
        ports: Ports {
            tcp: Vec::new(),
            udp: Vec::new(),
        },
    }
}

/// Returns the guests of `found`, each with whether the locket `locket` made it: each whose owner
/// text is the locket's and whose directory holds a disk, as its file states it; and each whose
/// owner text is not, which no guest of the locket's may take. A guest of the locket's with no
/// disk is not held, and is made again.
pub(crate) fn held(found: &[Found], locket: &Id<Locket>) -> Vec<Held<Machine>> {
    let held = found.iter().filter_map(|found| {
        let ours = (found.owner.as_deref()).is_some_and(|owner| provider::is_owner(owner, locket));
        let text = found.file.as_deref().unwrap_or_default();
        let thing = machine(found.host.clone(), settings(text));
        match (ours, found.disk) {
            (true, true) => Some(Held::owned(thing)),
            (true, false) => None,
            (false, _) => Some(Held {
                thing,
                owned: false,
            }),
        }
    });
    held.collect()
}

/// Returns `machine` as a plan shows it: the kind `machine`, its host, and its platform, memory
/// and disk; its settings as they are where they are no [`Guest`].
pub(crate) fn resource(machine: &Machine) -> Resource {
    let state = match guest(machine) {
        Ok(guest) => format!(
            "{}, {} memory, {} disk",
            machine.platform,
            Size(guest.memory),
            Size(guest.disk)
        ),
        Err(_) => format!("{} {}", machine.platform, machine.settings),
    };
    Resource {
        kind: KIND.to_owned(),
        name: machine.host.clone(),
        state,
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use locket::schema::identity::{Root, Seed};
    use locket::schema::provider::machine::{Machine, Platform, Ports};
    use locket::schema::{Error, Name};
    use toml::Table;

    use super::{Found, file, held, machine, resource, settings};

    /// The guests' directory of `component.toml`.
    const GUESTS: &str = "/Library/Application Support/locket/guests";

    /// The guest of `host` of the settings `settings`.
    fn guest(host: &str, settings: &str) -> Machine {
        Machine {
            host: host.into(),
            platform: Platform::Aarch64Linux,
            settings: settings.into(),
            credential: b"credential".to_vec(),
            ports: Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
        }
    }

    /// The guest `vm` of 12 GiB of memory and a disk of 100 GiB.
    fn vm() -> Machine {
        guest("vm", "{ memory = 12884901888, disk = 107374182400 }")
    }

    #[test]
    fn a_guests_file_is_the_hypervisors_own_with_home_sound_and_its_credentials_volume() {
        let written: Table = file(&vm(), GUESTS).expect("a file").parse().expect("TOML");
        let expected: Table = r#"
            name = "vm"
            directory = "/Library/Application Support/locket/guests/vm"
            memory = "12GiB"
            disk_size = "100GiB"
            home = true
            sound = { output = true, input = true }
            usb = [
                { image = "/Library/Application Support/locket/guests/vm/credential.img", read_only = true },
            ]
        "#
        .parse()
        .expect("TOML");
        assert_eq!(written, expected);
    }

    #[test]
    fn a_guest_read_from_its_file_is_the_guest_stated() {
        let written = file(&vm(), GUESTS).expect("a file");
        let read = machine("vm".into(), settings(&written));
        assert_eq!(resource(&read), resource(&vm()));
    }

    #[test]
    fn a_guest_of_settings_other_than_its_memory_and_disk_is_refused() {
        for settings in [
            "{ memory = 1, disk = 1, cpus = 4 }",
            "{ memory = 1 }",
            r#"{ memory = "12GiB", disk = 1 }"#,
        ] {
            assert_matches!(file(&guest("vm", settings), GUESTS), Err(Error::Reject(_)));
        }
    }

    #[test]
    fn a_guest_is_the_lockets_by_its_owner_and_held_once_it_has_a_disk() {
        let root = Seed::<Root>::from_hex(&"11".repeat(32)).expect("64 hex characters");
        let [ours, theirs] = ["home", "work"].map(|name| {
            let name: Name = name.parse().expect("a locket's name");
            root.child(&name).id()
        });
        let found = |host: &str, owner, disk| Found {
            host: host.into(),
            file: Some(file(&guest(host, "{ memory = 1, disk = 1 }"), GUESTS).expect("a file")),
            owner: Some(provider::owner(owner)),
            disk,
        };
        let found = [
            found("made", &ours, true),
            found("half", &ours, false),
            found("other", &theirs, true),
        ];
        let held = held(&found, &ours);
        let held: Vec<(&str, bool)> = (held.iter())
            .map(|held| (held.thing.host.as_str(), held.owned))
            .collect();
        assert_eq!(held, [("made", true), ("other", false)]);
    }
}
