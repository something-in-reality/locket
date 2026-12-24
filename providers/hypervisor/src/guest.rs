//! A guest as `hypervisor list` prints it, the plan of a Mac's guests, and a guest's `config.toml`.

use std::collections::BTreeMap;

use bytesize::ByteSize;
use controller::{Change, Found, Resources};
use locket::schema::declaration::{Image, Machine};
use locket::schema::{Error, Result};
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

pub(crate) type Wanted = Machine<Settings>;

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

/// Returns the name of the guest that is the resource `resource`.
pub(crate) fn name(resource: &str) -> &str {
    resource.strip_prefix("machine ").unwrap_or(resource)
}

/// Returns the changes that turn the guests `found` into those `wanted`.
pub(crate) fn plan(
    wanted: &BTreeMap<String, Wanted>,
    found: &Resources<Guest>,
) -> Vec<Change<Guest, Step>> {
    let made = wanted.iter().filter_map(|(resource, wanted)| {
        let name = name(resource).to_owned();
        let (settings, image) = (wanted.settings, wanted.image.clone());
        let configure = Step::Configure(name.clone(), settings);
        let Some(Found { state: guest, .. }) = found.get(resource) else {
            let steps = vec![
                Step::Create(name.clone(), image),
                configure,
                Step::Start(name),
            ];
            return Some(Change::to(resource, settings.guest(State::Running), steps));
        };
        if *guest == settings.guest(guest.state) {
            return None;
        }
        let state = match guest.state {
            State::Off => State::Off,
            State::Running | State::Before => State::Before,
        };
        let change = Change::to(resource, settings.guest(state), vec![configure]);
        Some(if guest.disk > Some(settings.disk) {
            change.refused("a guest's disk does not shrink")
        } else {
            change
        })
    });
    let unwanted = found
        .keys()
        .filter(|resource| !wanted.contains_key(*resource));
    let unwanted = unwanted.map(|resource| {
        let steps = vec![Step::Delete(name(resource).to_owned())];
        Change::delete(resource, steps).losing(CONTENTS)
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

    /// Returns each guest of the list, by its name.
    pub(crate) fn guests(self) -> BTreeMap<String, Guest> {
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
            (guest.name, found)
        });
        guests.collect()
    }
}

#[cfg(test)]
mod tests {
    use controller::test::plans_once;
    use locket::schema::declaration::{Digest, Ports};

    use super::*;
    use crate::Hypervisor;

    /// Returns the steps that give a guest of 12 GiB memory and 100 GiB disk `memory` and `disk`, and the state that
    /// it is in then.
    fn change(running: bool, memory: &str, disk: &str) -> Result<(Vec<Step>, State), String> {
        let list = format!(
            r#"{{"directory":"/Users/user/.hypervisor","guests":[{{"name":"guest","running":{running},
                "changed":false,"memory":"12GiB","disk_size":"100GiB","sound":{{"output":true}}}}]}}"#
        );
        let guests = List::read(list.as_bytes()).expect("a list").guests();
        let found = guests.into_iter();
        let found = found.map(|(name, guest)| (format!("machine {name}"), Found::ours(guest)));
        let found = found.collect();
        let settings = format!(r#"{{"memory":"{memory}","disk":"{disk}"}}"#);
        let wanted = Wanted {
            settings: serde_json::from_str(&settings).expect("a guest's settings"),
            ports: Ports::default(),
            image: Image {
                url: "https://images.example.org/base.raw.zst".to_owned(),
                digest: Digest([7; 32]),
            },
        };
        let wanted = [("machine guest".to_owned(), wanted)].into();
        plans_once::<Hypervisor>(&wanted, &found);
        let changes = plan(&wanted, &found);
        let [change] = <[_; 1]>::try_from(changes).expect("one change");
        let to = change.to.expect("the guest stays");
        Ok((change.steps?, to.state))
    }

    #[test]
    fn a_guest_that_differs_has_its_file_written_and_runs_as_before_until_its_next_start() {
        for (running, state) in [(true, State::Before), (false, State::Off)] {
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
