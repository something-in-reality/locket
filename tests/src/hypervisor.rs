//! [`Hypervisor`]: a Mac's hypervisor, as its command line `hypervisor` presents it.
//!
//! It models the invocations the `hypervisor` component runs: `list --json`; `apply <name>
//! --memory <size> --disk <size> --label <key>=<value>`, followed by `--image -` for a new guest,
//! whose disk is then its standard input; and `delete <name>`. Any other invocation exits with
//! status 2, as the program refuses arguments it does not recognize. A guest that is created
//! joins as a host, as its launchd agent starts it.

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::Mutex;
use schema::Name;
use serde_json::json;

use crate::programs::Output;

/// A guest the hypervisor defines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guest {
    /// Its memory, as given to `--memory`.
    pub memory: String,
    /// The size of its disk, as given to `--disk`.
    pub disk: String,
    /// Its labels.
    pub labels: BTreeMap<String, String>,
    /// Its disk, as read from `--image -`.
    pub image: Vec<u8>,
}

/// A Mac's hypervisor: its guests, by name. Clones share the same guests.
#[derive(Debug, Clone, Default)]
pub struct Hypervisor(Arc<Mutex<BTreeMap<Name, Guest>>>);

impl Hypervisor {
    /// Returns the guests, by name.
    #[must_use]
    pub fn guests(&self) -> BTreeMap<Name, Guest> {
        self.0.lock().clone()
    }

    /// Adds the guest `guest` named `name`, as a person creates one with the hypervisor's own
    /// command.
    pub fn insert(&self, name: Name, guest: Guest) {
        self.0.lock().insert(name, guest);
    }

    /// Runs `hypervisor` with the arguments `words` and the standard input `stdin`. Returns its
    /// output, and the guest it created, if any.
    pub(crate) fn run(&self, words: &[&str], stdin: Vec<u8>) -> (Output, Option<Name>) {
        let mut guests = self.0.lock();
        match words {
            ["list", "--json"] => {
                let listed = guests.iter().map(|(name, guest)| {
                    json!({ "name": name.as_str(), "running": true, "memory": guest.memory,
                        "disk": guest.disk, "labels": guest.labels, "displays": [] })
                });
                let listed = serde_json::Value::Array(listed.collect());
                (Output::ok(format!("{listed}\n")), None)
            }
            [
                "apply",
                name,
                "--memory",
                memory,
                "--disk",
                disk,
                "--label",
                label,
                image @ ..,
            ] if matches!(image, [] | ["--image", "-"]) => {
                let (Ok(name), Some((key, value))) = (name.parse::<Name>(), label.split_once('='))
                else {
                    return (Output::failed("error: invalid value", 2), None);
                };
                let labels = BTreeMap::from([(key.to_owned(), value.to_owned())]);
                if let Some(guest) = guests.get_mut(&name) {
                    guest.memory = (*memory).to_owned();
                    guest.disk = (*disk).to_owned();
                    guest.labels = labels;
                    return (Output::ok(Vec::new()), None);
                }
                if image.is_empty() {
                    let refused =
                        format!("guest `{name}` has no disk; give its image with `--image`");
                    return (Output::failed(&refused, 1), None);
                }
                let guest = Guest {
                    memory: (*memory).to_owned(),
                    disk: (*disk).to_owned(),
                    labels,
                    image: stdin,
                };
                guests.insert(name.clone(), guest);
                (Output::ok(format!("{name} starts\n")), Some(name))
            }
            ["delete", name] => match guests.remove(*name) {
                Some(_) => (Output::ok(Vec::new()), None),
                None => {
                    let refused = format!("guest `{name}` does not exist");
                    (Output::failed(&refused, 1), None)
                }
            },
            _ => (
                Output::failed("hypervisor: an invocation not modelled", 2),
                None,
            ),
        }
    }
}
