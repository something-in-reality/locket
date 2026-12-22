//! [`Hypervisor`]: the program `hypervisor` of a Mac, and the guests it keeps.
//!
//! It answers `list --json`, `apply <name> --json` with a guest's memory, disk, labels and image, and
//! `delete <name>`, as the program does. A guest made from an image joins the locket's hosts, as it
//! does when it boots.

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _};

use parking_lot::Mutex;
use schema::Name;
use serde_json::{Value, json};

use crate::hosts::Hosts;
use crate::programs::Output;

/// A guest of a Mac.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Guest {
    /// The limit of its memory in bytes.
    pub memory: Option<u64>,
    /// The size of its disk in bytes.
    pub disk: Option<u64>,
    /// Its labels.
    pub labels: BTreeMap<String, String>,
    /// Whether it runs.
    pub running: bool,
}

/// The program `hypervisor` of a Mac.
#[derive(Debug, Default)]
pub struct Hypervisor {
    guests: Mutex<BTreeMap<String, Guest>>,
}

impl Hypervisor {
    /// Returns each guest, by name.
    #[must_use]
    pub fn guests(&self) -> BTreeMap<String, Guest> {
        self.guests.lock().clone()
    }

    /// Defines the guest `name` as `guest`, as a person does with the program.
    pub fn define(&self, name: &str, guest: Guest) {
        self.guests.lock().insert(name.to_owned(), guest);
    }

    /// Runs the program with `arguments`, given `input`, for a Mac of `hosts`.
    pub(crate) async fn run(&self, hosts: &Hosts, arguments: &[&str], input: &[u8]) -> Output {
        match arguments {
            ["list", "--json"] => Output::ok(self.list().to_string()),
            ["apply", name, "--json", options @ ..] => match options_of(options) {
                Some((asked, image)) => self.apply(hosts, name, asked, image.then_some(input)),
                None => Output::failed("error: unexpected argument", 2),
            },
            ["delete", name] => {
                if self.guests.lock().remove(*name).is_none() {
                    return Output::failed(&format!("error: no guest `{name}`"), 1);
                }
                if let Ok(host) = name.parse::<Name>()
                    && let Err(error) = hosts.deleted(&host).await
                {
                    return Output::failed(&format!("error: {error}"), 1);
                }
                Output::default()
            }
            _ => Output::failed("error: a command that the stand-in does not model", 2),
        }
    }

    /// Returns what `list --json` prints.
    fn list(&self) -> Value {
        let guests = self.guests.lock();
        let guests = guests.iter().map(|(name, guest)| {
            json!({
                "name": name,
                "running": guest.running,
                "memory": guest.memory.map(|memory| format!("{memory}B")),
                "disk": guest.disk.map(|disk| format!("{disk}B")),
                "labels": guest.labels,
            })
        });
        guests.collect()
    }

    /// Defines the guest `name` as `asked`, and starts it. One with no disk is made from `image`, a
    /// compressed disk, and a disk never shrinks.
    fn apply(&self, hosts: &Hosts, name: &str, asked: Guest, image: Option<&[u8]>) -> Output {
        let mut guests = self.guests.lock();
        let before = guests.get(name).cloned();
        match (&before, image) {
            (Some(before), _) if before.disk > asked.disk => {
                let refused = json!([{
                    "property": "disk",
                    "old": format!("{:?}", before.disk),
                    "new": format!("{:?}", asked.disk),
                    "effect": "refused",
                    "reason": "a disk never shrinks",
                }]);
                return Output {
                    stdout: refused.to_string().into(),
                    ..Output::failed("error: refused", 1)
                };
            }
            (Some(_), _) => {}
            (None, None) => return Output::failed("error: a new guest needs an image", 1),
            (None, Some(image)) => {
                let mut disk = Vec::new();
                let frame = ruzstd::decoding::StreamingDecoder::new(image);
                let whole = frame.is_ok_and(|mut frame| frame.read_to_end(&mut disk).is_ok());
                if !whole {
                    return Output::failed("error: failed to decompress the image", 1);
                }
                if let Ok(host) = name.parse::<Name>() {
                    let esp = Cursor::new(crate::vendors::esp(disk));
                    hosts.joined(&host, crate::vendors::credential(esp));
                }
            }
        }
        guests.insert(name.to_owned(), asked);
        Output::ok("[]")
    }
}

/// Returns the guest that `options` of `apply` define, and whether its image is on standard input, or
/// `None` for an option that the stand-in does not model.
fn options_of(mut options: &[&str]) -> Option<(Guest, bool)> {
    let mut guest = Guest {
        running: true,
        ..Guest::default()
    };
    let size = |text: &str| text.strip_suffix('B')?.parse().ok();
    let mut image = false;
    loop {
        options = match options {
            [] => return Some((guest, image)),
            ["--memory", memory, rest @ ..] => {
                guest.memory = Some(size(memory)?);
                rest
            }
            ["--disk", disk, rest @ ..] => {
                guest.disk = Some(size(disk)?);
                rest
            }
            ["--image", "-", rest @ ..] => {
                image = true;
                rest
            }
            [label, rest @ ..] => {
                let (key, value) = label.strip_prefix("--label=")?.split_once('=')?;
                guest.labels.insert(key.to_owned(), value.to_owned());
                rest
            }
        };
    }
}
