//! A guest as `hypervisor list` prints it, the plan of a Mac's guests, and a guest's `config.toml`.

use std::collections::BTreeMap;

use bytesize::ByteSize;
use controller::{Change, Found, Things};
use locket::schema::declaration::Image;
use locket::schema::{Error, Name, Result};
use provider::disk::CONTENTS;
use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, TomlError, value};

/// What is known of a guest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Guest {
    /// The memory that its `config.toml` gives it, or `None` for the hypervisor's default.
    pub(crate) memory: Option<ByteSize>,
    /// The size that its `config.toml` has its disk grow to, if it says one.
    pub(crate) disk: Option<ByteSize>,
    /// Whether it runs.
    pub(crate) state: State,
}

/// Whether a guest runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum State {
    /// It is off.
    Off,
    /// It runs as its `config.toml` says.
    Running,
    /// It runs, and its `config.toml` was written since it started.
    #[serde(rename = "running as before until its next start")]
    Before,
}

/// `hosts.<host>.machine.hypervisor` less its `host`, as the declaration writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    memory: ByteSize,
    disk: ByteSize,
}

impl Settings {
    /// Returns the guest that these settings configure, in `state`.
    fn guest(self, state: State) -> Guest {
        Guest {
            memory: Some(self.memory),
            disk: Some(self.disk),
            state,
        }
    }

    /// Returns `file`, the text of a guest's `config.toml`, with these settings. Its other keys stay as
    /// they are.
    ///
    /// # Errors
    ///
    /// Returns the error of a text that is not TOML.
    pub(crate) fn write(self, file: &str) -> Result<String, TomlError> {
        let mut file: DocumentMut = file.parse()?;
        file["memory"] = value(text(self.memory));
        file["disk_size"] = value(text(self.disk));
        Ok(file.to_string())
    }
}

/// Returns `size` as the hypervisor reads it, a whole number of the largest unit that divides it.
fn text(ByteSize(size): ByteSize) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let unit = (size.trailing_zeros() as usize / 10).min(UNITS.len() - 1);
    format!("{}{}", size >> (10 * unit), UNITS[unit])
}

/// A guest that the declaration wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) settings: Settings,
    /// The image its disk is made from.
    pub(crate) image: Image,
}

/// One step of a change of the guest that it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Makes the guest's directory, with its disk.
    Create(String, Image),
    /// Writes the settings in the guest's `config.toml`.
    Configure(String, Settings),
    /// Starts the guest.
    Start(String),
    /// Stops the guest and deletes its directory.
    Delete(String),
}

/// Returns the name of the thing that is the guest `name`.
pub(crate) fn thing(name: &str) -> String {
    format!("machine {name}")
}

/// Returns the changes that turn the guests `found` into those `wanted`, by name: each that is missing
/// is made and started, the settings of each that differs are written, and each that is not wanted is
/// deleted.
pub(crate) fn plan(wanted: &BTreeMap<Name, Wanted>, found: &Things<Guest>) -> Vec<Change<Step>> {
    let made = wanted.iter().filter_map(|(name, wanted)| {
        let (thing, name) = (thing(name.as_str()), name.to_string());
        let (settings, image) = (wanted.settings, wanted.image.clone());
        let configure = Step::Configure(name.clone(), settings);
        let Some(Found { state: guest, .. }) = found.get(&thing) else {
            let steps = vec![
                Step::Create(name.clone(), image),
                configure,
                Step::Start(name),
            ];
            return Some(Change::to(thing, &settings.guest(State::Running), steps));
        };
        if *guest == settings.guest(guest.state) {
            return None;
        }
        let state = match guest.state {
            State::Off => State::Off,
            State::Running | State::Before => State::Before,
        };
        let change = Change::to(thing, &settings.guest(state), vec![configure]);
        Some(if guest.disk > Some(settings.disk) {
            change.refused("a guest's disk does not shrink")
        } else {
            change
        })
    });
    let unwanted = found.keys().filter_map(|thing| {
        let name = thing.strip_prefix("machine ")?;
        let kept = wanted.keys().any(|wanted| wanted.as_str() == name);
        let change = Change::delete(thing, vec![Step::Delete(name.to_owned())]);
        (!kept).then(|| change.losing(CONTENTS))
    });
    made.chain(unwanted).collect()
}

/// What `hypervisor list --json` prints.
#[derive(Debug, Deserialize)]
pub(crate) struct List {
    /// The directory that has a directory for each guest.
    pub(crate) directory: String,
    guests: Vec<Listed>,
}

/// A guest as `hypervisor list --json` prints it.
#[derive(Debug, Deserialize)]
struct Listed {
    name: String,
    running: bool,
    changed: bool,
    memory: Option<ByteSize>,
    disk_size: Option<ByteSize>,
}

impl List {
    /// Reads `printed`, what `hypervisor list --json` prints.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if it is not such a list.
    pub(crate) fn read(printed: &[u8]) -> Result<List> {
        serde_json::from_slice(printed)
            .map_err(|error| Error::Retry(format!("`hypervisor list` is not a list: {error}")))
    }

    /// Returns the guests of the list. Nothing says who made one but the controller's events.
    pub(crate) fn things(self) -> Things<Guest> {
        let guests = self.guests.into_iter().map(|guest| {
            let state = match (guest.running, guest.changed) {
                (false, _) => State::Off,
                (true, false) => State::Running,
                (true, true) => State::Before,
            };
            let found = Guest {
                memory: guest.memory,
                disk: guest.disk_size,
                state,
            };
            (thing(&guest.name), Found::unmarked(found))
        });
        guests.collect()
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::declaration::Digest;

    use super::*;

    /// Returns `hosts.guest.machine.hypervisor` with `memory` and `disk`.
    fn wanted(memory: &str, disk: &str) -> BTreeMap<Name, Wanted> {
        let settings = format!(r#"{{"memory":"{memory}","disk":"{disk}"}}"#);
        let wanted = Wanted {
            settings: serde_json::from_str(&settings).expect("a guest's settings"),
            image: Image {
                url: "https://images.example.org/base.raw.zst".to_owned(),
                digest: Digest([7; 32]),
            },
        };
        [("guest".parse().expect("a name"), wanted)].into()
    }

    /// Returns `guest`, with a 12 GiB memory and a 100 GiB disk, as the hypervisor lists it.
    fn listed(running: bool, changed: bool) -> Things<Guest> {
        let list = format!(
            r#"{{"directory":"/Users/a/.hypervisor","guests":[{{"name":"guest","running":{running},
                "changed":{changed},"memory":"12GiB","disk_size":"100GiB",
                "sound":{{"output":true,"input":true}}}}]}}"#
        );
        List::read(list.as_bytes()).expect("a list").things()
    }

    /// Returns what the one change of `changes` makes of the guest, and its steps.
    fn change(changes: Vec<Change<Step>>) -> (Option<String>, Result<Vec<Step>, String>) {
        let [change] = <[_; 1]>::try_from(changes).expect("one change");
        assert_eq!(change.thing, "machine guest");
        (change.to.map(|to| to.to_string()), change.steps)
    }

    #[test]
    fn a_guest_that_is_as_declared_is_left_alone_whether_it_runs_or_not() {
        for (running, changed) in [(true, false), (true, true), (false, false)] {
            let found = listed(running, changed);
            assert_eq!(plan(&wanted("12GiB", "100 GiB"), &found), []);
        }
    }

    #[test]
    fn a_missing_guest_is_made_and_started() {
        let wanted = wanted("12GiB", "100GiB");
        let (_, steps) = change(plan(&wanted, &Things::new()));
        let Wanted { settings, image } = wanted[&Name::from_static("guest")].clone();
        let name = "guest".to_owned();
        let expected = [
            Step::Create(name.clone(), image),
            Step::Configure(name.clone(), settings),
            Step::Start(name),
        ];
        assert_eq!(steps.as_deref(), Ok(&expected[..]));
    }

    #[test]
    fn a_guest_that_differs_has_its_file_written_and_is_not_started() {
        let states = [
            (true, false, "running as before until its next start"),
            (true, true, "running as before until its next start"),
            (false, false, "off"),
        ];
        for (running, changed, state) in states {
            let (to, steps) = change(plan(&wanted("8GiB", "200GiB"), &listed(running, changed)));
            let to = to.expect("the guest stays");
            assert!(to.contains(&format!(r#""state":"{state}""#)), "{to}");
            assert!(matches!(steps.as_deref(), Ok([Step::Configure(..)])));
        }
    }

    #[test]
    fn a_guests_disk_does_not_shrink() {
        let (_, steps) = change(plan(&wanted("12GiB", "50GiB"), &listed(true, false)));
        assert!(steps.is_err());
    }

    #[test]
    fn a_guest_that_is_no_longer_declared_is_deleted() {
        let changes = plan(&BTreeMap::new(), &listed(true, false));
        assert_eq!(changes[0].loses.as_deref(), Some(CONTENTS));
        assert_eq!(
            change(changes),
            (None, Ok(vec![Step::Delete("guest".to_owned())]))
        );
    }

    #[test]
    fn a_file_keeps_what_the_declaration_does_not_say() {
        let settings = wanted("12GiB", "1024 GiB")[&Name::from_static("guest")].settings;
        let new = "memory = \"12GiB\"\ndisk_size = \"1TiB\"\n";
        assert_eq!(settings.write("").expect("TOML"), new);
        let file = "# mine\nhome = true\nmemory = \"4GiB\"\n\n[sound]\ninput = false\n";
        let written = "# mine\nhome = true\nmemory = \"12GiB\"\ndisk_size = \"1TiB\"\n\n[sound]\ninput = false\n";
        assert_eq!(settings.write(file).expect("TOML"), written);
        assert_eq!(settings.write(written).expect("TOML"), written);
        settings.write("memory =").expect_err("no TOML");
    }
}
