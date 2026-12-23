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
    /// What its `config.toml` gives it, or `None` for the hypervisor's default.
    pub(crate) memory: Option<ByteSize>,
    /// The size that its `config.toml` has its disk grow to, if it says one.
    pub(crate) disk: Option<ByteSize>,
    pub(crate) state: State,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum State {
    Off,
    Running,
    /// It runs, and its `config.toml` was written since it started.
    #[serde(rename = "running as before until its next start")]
    Before,
}

/// `hosts.<host>.machine.hypervisor` less its `host`.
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

    /// Returns `file`, the text of a guest's `config.toml`, with these settings. Its other keys stay.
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) settings: Settings,
    /// The image its disk is made from.
    pub(crate) image: Image,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Makes the guest's directory, with its disk.
    Create(String, Image),
    /// Writes the settings in the guest's `config.toml`.
    Configure(String, Settings),
    Start(String),
    /// Stops the guest and deletes its directory.
    Delete(String),
}

pub(crate) fn thing(name: &str) -> String {
    format!("machine {name}")
}

/// Returns the changes that turn the guests `found` into those `wanted`.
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
    /// Has a directory for each guest.
    pub(crate) directory: String,
    guests: Vec<Listed>,
}

#[derive(Debug, Deserialize)]
struct Listed {
    name: String,
    running: bool,
    changed: bool,
    memory: Option<ByteSize>,
    disk_size: Option<ByteSize>,
}

impl List {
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

    /// Returns the steps that give a guest of 12 GiB memory and 100 GiB disk `memory` and `disk`, and the state that
    /// it is in then.
    fn change(running: bool, memory: &str, disk: &str) -> Result<(Vec<Step>, String), String> {
        let list = format!(
            r#"{{"directory":"/Users/user/.hypervisor","guests":[{{"name":"guest","running":{running},
                "changed":false,"memory":"12GiB","disk_size":"100GiB","sound":{{"output":true}}}}]}}"#
        );
        let found = List::read(list.as_bytes()).expect("a list").things();
        let settings = format!(r#"{{"memory":"{memory}","disk":"{disk}"}}"#);
        let wanted = Wanted {
            settings: serde_json::from_str(&settings).expect("a guest's settings"),
            image: Image {
                url: "https://images.example.org/base.raw.zst".to_owned(),
                digest: Digest([7; 32]),
            },
        };
        let changes = plan(&[(Name::from_static("guest"), wanted)].into(), &found);
        let [change] = <[_; 1]>::try_from(changes).expect("one change");
        let to = change.to.expect("the guest stays");
        Ok((change.steps?, to["state"].to_string()))
    }

    #[test]
    fn a_guest_that_differs_has_its_file_written_and_runs_as_before_until_its_next_start() {
        let before = r#""running as before until its next start""#;
        for (running, state) in [(true, before), (false, r#""off""#)] {
            let (steps, to) = change(running, "8GiB", "200GiB").expect("steps");
            assert!(matches!(steps[..], [Step::Configure(..)]), "{steps:?}");
            assert_eq!(to, state);
        }
    }

    #[test]
    fn a_guests_disk_does_not_shrink() {
        assert!(change(true, "12GiB", "50GiB").is_err());
    }
}
