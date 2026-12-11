//! A Mac's guest as the hypervisor's own files state it: its file, `<host>.toml` in the guests'
//! directory, and its directory, `<host>/`, which holds its disk ([`DISK`]), the volume of its
//! credential ([`VOLUME`]) and the locket's owner text ([`OWNER`]).
//!
//! A guest's file is the table `locket.toml` states of it, in the hypervisor's grammar and with
//! its keys, with what the locket adds: `name`, the host; `directory`, its directory; and the
//! credential's volume as a read-only USB disk, the last of `usb`. A guest as held is the table
//! its file holds less those, so a stated table and the file written of it are one state.

use locket::schema::Name;
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::machine::{KIND, Machine, Platform, Ports};
use locket::schema::{Error, Result};
use provider::Held;
use toml::{Table, Value};

/// The file of a guest's disk in its directory, which the Mac's hypervisor boots.
pub(crate) const DISK: &str = "disk.raw";

/// The file of the volume of a guest's credential in its directory.
pub(crate) const VOLUME: &str = "credential.img";

/// The file of the locket's owner text in a guest's directory.
pub(crate) const OWNER: &str = "owner";

/// The suffix of a file written beside its place, renamed there once whole.
pub(crate) const PART: &str = ".part";

/// The keys of a guest's file the locket states: its name and its directory.
const STATED: [&str; 2] = ["name", "directory"];

/// The key of a guest's file that lists its USB disks, the credential's volume last.
const USB: &str = "usb";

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

/// Returns the read-only USB disk of the volume of `host`'s credential, in the guests'
/// directory `guests`.
fn volume(guests: &str, host: &str) -> Value {
    let mut usb = Table::new();
    usb.insert(
        "image".into(),
        Value::String(format!("{guests}/{host}/{VOLUME}")),
    );
    usb.insert("read_only".into(), Value::Boolean(true));
    Value::Table(usb)
}

/// Returns `machine`'s guest file, in the guests' directory `guests`: its table, with its name,
/// its directory and its credential's volume.
///
/// # Errors
///
/// [`Error::Reject`] where its host is no host's name, its platform is other than
/// `aarch64-linux`, or its table is no TOML inline table, states `name` or `directory`, or
/// states a `usb` other than a list.
pub(crate) fn file(machine: &Machine, guests: &str) -> Result<String> {
    let host = &machine.host;
    let refused = |why: &str| Err(Error::Reject(format!("guest `{host}` {why}")));
    if host.parse::<Name>().is_err() {
        return refused("is named by no host's name");
    }
    if machine.platform != Platform::Aarch64Linux {
        return refused("is not `aarch64-linux`, the one platform of a Mac's guests");
    }
    let mut table: Table = provider::table(&format!("guest `{host}`"), &machine.settings)?;
    if let Some(key) = STATED.into_iter().find(|key| table.contains_key(*key)) {
        return refused(&format!("states `{key}`, which the locket states"));
    }
    let Value::Array(mut usb) = table.remove(USB).unwrap_or(Value::Array(Vec::new())) else {
        return refused("states a `usb` other than a list");
    };
    usb.push(volume(guests, host));
    table.insert("name".into(), Value::String(host.clone()));
    table.insert(
        "directory".into(),
        Value::String(format!("{guests}/{host}")),
    );
    table.insert(USB.into(), Value::Array(usb));
    Ok(toml::to_string(&table).expect("a table of TOML's values writes"))
}

/// Returns the table of the guest file `text` of `host`, in the guests' directory `guests`: its
/// table less what the locket adds, as [`canonical`] writes it; the text as it is where it is no
/// TOML table.
pub(crate) fn table(text: &str, guests: &str, host: &str) -> String {
    let Ok(mut table) = text.parse::<Table>() else {
        return text.to_owned();
    };
    for key in STATED {
        table.remove(key);
    }
    if let Some(Value::Array(usb)) = table.get_mut(USB) {
        let volume = volume(guests, host);
        usb.retain(|disk| *disk != volume);
    }
    canonical(table)
}

/// Returns `table` as a TOML inline table, each table's keys in order and no empty `usb`, so a
/// table and the file written of it read alike.
fn canonical(mut table: Table) -> String {
    if matches!(table.get(USB), Some(Value::Array(usb)) if usb.is_empty()) {
        table.remove(USB);
    }
    sorted(Value::Table(table)).to_string()
}

/// Returns `value` with the keys of each of its tables in order.
fn sorted(value: Value) -> Value {
    match value {
        Value::Table(table) => {
            let mut entries: Vec<(String, Value)> = table.into_iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
            let entries = entries.into_iter().map(|(key, value)| (key, sorted(value)));
            Value::Table(entries.collect())
        }
        Value::Array(values) => Value::Array(values.into_iter().map(sorted).collect()),
        value => value,
    }
}

/// Returns the guest of `host` whose table is `settings`, as the Mac holds it.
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

/// Returns the guests of `found`, in the guests' directory `guests`, each with whether the locket
/// `locket` made it: each whose owner text is the locket's and whose directory holds a disk, as
/// its file states it; and each whose owner text is not, which no guest of the locket's may take.
/// A guest of the locket's with no disk is not held, and is made again.
pub(crate) fn held(found: &[Found], guests: &str, locket: &Id<Locket>) -> Vec<Held<Machine>> {
    let held = found.iter().filter_map(|found| {
        let ours = (found.owner.as_deref()).is_some_and(|owner| provider::is_owner(owner, locket));
        let text = found.file.as_deref().unwrap_or_default();
        let settings = table(text, guests, &found.host);
        let thing = machine(found.host.clone(), settings);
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

/// Returns `machine` as a plan shows it: the kind `machine`, its host, and its platform and its
/// table, as [`canonical`] writes it where it is a TOML inline table.
pub(crate) fn resource(machine: &Machine) -> Resource {
    let table = provider::table::<Table>("a guest", &machine.settings)
        .map_or_else(|_| machine.settings.clone(), canonical);
    Resource {
        kind: KIND.to_owned(),
        name: machine.host.clone(),
        state: format!("{} {table}", machine.platform),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use locket::schema::identity::{Root, Seed};
    use locket::schema::provider::machine::{Machine, Platform, Ports};
    use locket::schema::{Error, Name};
    use toml::Table;

    use super::{Found, file, held, machine, resource, table};

    /// The guests' directory of `component.toml`.
    const GUESTS: &str = "/Library/Application Support/locket/guests";

    /// The guest of `host` of the table `settings`.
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

    /// The guest `vm` of the table `settings`.
    fn vm(settings: &str) -> Machine {
        guest("vm", settings)
    }

    #[test]
    fn a_guests_file_is_its_table_with_its_name_directory_and_credential_volume() {
        let stated = vm(r#"{ memory = "12GiB", usb = [{ image = "/extra.img" }] }"#);
        let written: Table = file(&stated, GUESTS)
            .expect("a file")
            .parse()
            .expect("TOML");
        let expected: Table = r#"
            memory = "12GiB"
            name = "vm"
            directory = "/Library/Application Support/locket/guests/vm"
            usb = [
                { image = "/extra.img" },
                { image = "/Library/Application Support/locket/guests/vm/credential.img", read_only = true },
            ]
        "#
        .parse()
        .expect("TOML");
        assert_eq!(written, expected);
    }

    #[test]
    fn a_guest_read_from_its_file_is_the_guest_stated() {
        let stated =
            vm(r#"{ sound = { output = true, input = true }, home = true, memory = "12GiB" }"#);
        let written = file(&stated, GUESTS).expect("a file");
        let read = machine("vm".into(), table(&written, GUESTS, "vm"));
        assert_eq!(resource(&read), resource(&stated));
    }

    #[test]
    fn a_table_stating_what_the_locket_states_is_refused() {
        for settings in [r#"{ name = "other" }"#, r#"{ directory = "/tmp" }"#] {
            assert_matches!(file(&vm(settings), GUESTS), Err(Error::Reject(_)));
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
            file: Some(file(&guest(host, "{}"), GUESTS).expect("a file")),
            owner: Some(provider::owner(owner)),
            disk,
        };
        let found = [
            found("made", &ours, true),
            found("half", &ours, false),
            found("other", &theirs, true),
        ];
        let held = held(&found, GUESTS, &ours);
        let held: Vec<(&str, bool)> = (held.iter())
            .map(|held| (held.thing.host.as_str(), held.owned))
            .collect();
        assert_eq!(held, [("made", true), ("other", false)]);
    }
}
