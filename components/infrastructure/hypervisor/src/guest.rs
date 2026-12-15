//! A Mac's guest as the hypervisor's command line describes it: the arguments of `hypervisor
//! apply` for a configured guest, and the guests `hypervisor list --json` prints.
//!
//! A guest's settings are its memory and the size of its disk, which `apply` receives as
//! `--memory` and `--disk`; its home and sound are the hypervisor's defaults. The locket's owner
//! text is the guest's label [`LABEL`].

use bytesize::ByteSize;
use infrastructure::Held;
use locket::schema::Name;
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::machine::{KIND, Machine, Platform, Ports};
use locket::schema::{Error, Result};
use serde::{Deserialize, Serialize};

/// The label whose value is the owner text of the locket that applied the guest.
pub(crate) const LABEL: &str = "locket";

/// A guest's settings: its memory and the size of its disk, each in a binary unit, as `12GiB`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Guest {
    /// The memory.
    memory: String,
    /// The size of the disk.
    disk: String,
}

/// A guest as `hypervisor list --json` prints it, with the fields the locket reads.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Listed {
    /// The guest's name, which is its host.
    pub(crate) name: String,
    /// The memory its definition configures, if any.
    pub(crate) memory: Option<String>,
    /// The size of the disk its definition configures, if any.
    pub(crate) disk: Option<String>,
    /// Its labels.
    #[serde(default)]
    pub(crate) labels: std::collections::BTreeMap<String, String>,
}

/// The sizes of a listed guest, in the form of a machine's settings; a size not configured is
/// left out.
#[derive(Serialize)]
struct Sizes<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    memory: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk: Option<&'a str>,
}

/// Returns the guest configured by `machine`.
///
/// # Errors
///
/// [`Error::Reject`] if its host is not a valid host name, its platform is not `aarch64-linux`,
/// or its settings are not a valid [`Guest`].
fn guest(machine: &Machine) -> Result<Guest> {
    let host = &machine.host;
    let refused = |why: &str| Err(Error::Reject(format!("guest `{host}` {why}")));
    if host.parse::<Name>().is_err() {
        return refused("does not match a host name");
    }
    if machine.platform != Platform::Aarch64Linux {
        return refused("must be `aarch64-linux`, the only platform for guests of a Mac");
    }
    infrastructure::table(&format!("guest `{host}`"), &machine.settings)
}

/// Checks that `machine` is a guest the hypervisor can apply.
///
/// # Errors
///
/// As [`guest`].
pub(crate) fn check(machine: &Machine) -> Result<()> {
    guest(machine).map(drop)
}

/// Returns the arguments of `hypervisor apply` for `machine`, labelled as the locket `locket`'s:
/// its name, `--memory`, `--disk` and `--label`, and `--image -` if `image` is true.
///
/// # Errors
///
/// As [`guest`].
pub(crate) fn apply(machine: &Machine, locket: &Id<Locket>, image: bool) -> Result<Vec<String>> {
    let guest = guest(machine)?;
    let label = format!("{LABEL}={}", infrastructure::owner(locket));
    let mut arguments = [
        "apply",
        &machine.host,
        "--memory",
        &guest.memory,
        "--disk",
        &guest.disk,
        "--label",
        &label,
    ]
    .map(str::to_owned)
    .to_vec();
    if image {
        arguments.extend(["--image".to_owned(), "-".to_owned()]);
    }
    Ok(arguments)
}

/// Returns the guest of `host` with the settings `settings`, as it exists on the Mac.
fn machine(host: String, settings: String) -> Machine {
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

/// Returns `machine` as it exists once applied: its settings as written by the locket.
pub(crate) fn applied(stated: &Machine) -> Machine {
    machine(stated.host.clone(), stated.settings.clone())
}

/// Returns the guests in `listed`, each with whether its label [`LABEL`] marks it as the locket
/// `locket`'s.
pub(crate) fn held(listed: Vec<Listed>, locket: &Id<Locket>) -> Vec<Held<Machine>> {
    let held = listed.into_iter().map(|listed| {
        let owned =
            (listed.labels.get(LABEL)).is_some_and(|owner| infrastructure::is_owner(owner, locket));
        let sizes = Sizes {
            memory: listed.memory.as_deref(),
            disk: listed.disk.as_deref(),
        };
        let thing = machine(listed.name, infrastructure::written(&sizes));
        Held { thing, owned }
    });
    held.collect()
}

/// Returns `held` with the settings of `stated` if each of its sizes is the same number of bytes
/// as the stated one, as `4096MiB` is `4GiB`; otherwise returns `held` unchanged.
pub(crate) fn as_stated(held: &Machine, stated: &Machine) -> Machine {
    let bytes = |size: &str| size.parse::<ByteSize>().ok();
    let same = |a: &str, b: &str| bytes(a).is_some_and(|a| Some(a) == bytes(b));
    match (guest(held), guest(stated)) {
        (Ok(a), Ok(b)) if same(&a.memory, &b.memory) && same(&a.disk, &b.disk) => applied(stated),
        _ => held.clone(),
    }
}

/// Returns `machine` as a plan shows it: the kind `machine`, its host, and its platform, memory
/// and disk. If its settings are not a valid [`Guest`], shows them unchanged.
pub(crate) fn resource(machine: &Machine) -> Resource {
    let state = match guest(machine) {
        Ok(guest) => format!(
            "{}, {} memory, {} disk",
            machine.platform, guest.memory, guest.disk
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

    use locket::schema::identity::{Id, Locket, Root, Seed};
    use locket::schema::provider::machine::{Machine, Platform, Ports};
    use locket::schema::{Error, Name};

    use super::{Listed, apply, as_stated, held, resource};

    /// Returns the guest of `host` with the settings `settings`.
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

    /// Returns the ids of the lockets `home` and `work` of one key.
    fn lockets() -> [Id<Locket>; 2] {
        let root = Seed::<Root>::from_hex(&"11".repeat(32)).expect("64 hex characters");
        ["home", "work"].map(|name| {
            let name: Name = name.parse().expect("a locket's name");
            root.child(&name).id()
        })
    }

    #[test]
    fn a_guest_is_applied_with_its_memory_disk_and_owner_label_only() {
        let [home, _] = lockets();
        let vm = guest("vm", r#"{ memory = "12GiB", disk = "100GiB" }"#);
        let label = format!("locket={}", infrastructure::owner(&home));
        let expected = [
            "apply", "vm", "--memory", "12GiB", "--disk", "100GiB", "--label", &label, "--image",
            "-",
        ];
        assert_eq!(apply(&vm, &home, true).expect("arguments"), expected);
        let changed = apply(&vm, &home, false).expect("arguments");
        assert_eq!(changed, expected[..8]);
    }

    #[test]
    fn a_guest_of_settings_other_than_its_memory_and_disk_is_refused() {
        let [home, _] = lockets();
        for settings in [
            r#"{ memory = "1GiB", disk = "1GiB", cpus = 4 }"#,
            r#"{ memory = "1GiB" }"#,
            r#"{ memory = "12GiB", disk = 1 }"#,
        ] {
            let refused = apply(&guest("vm", settings), &home, true);
            assert_matches!(refused, Err(Error::Reject(_)));
        }
    }

    #[test]
    fn a_guest_is_the_lockets_by_its_label() {
        let [home, work] = lockets();
        let listed = |name: &str, owner: Option<&Id<Locket>>| Listed {
            name: name.into(),
            memory: Some("1GiB".into()),
            disk: Some("1GiB".into()),
            labels: owner
                .map(|owner| ("locket".to_owned(), infrastructure::owner(owner)))
                .into_iter()
                .collect(),
        };
        let listed = vec![
            listed("made", Some(&home)),
            listed("other", Some(&work)),
            listed("plain", None),
        ];
        let held = held(listed, &home);
        let held: Vec<(&str, bool)> = (held.iter())
            .map(|held| (held.thing.host.as_str(), held.owned))
            .collect();
        assert_eq!(held, [("made", true), ("other", false), ("plain", false)]);
    }

    #[test]
    fn a_listed_guest_is_the_stated_guest_where_its_sizes_are_the_same_bytes() {
        let [home, _] = lockets();
        let listed: Vec<Listed> = serde_json::from_str(&format!(
            r#"[{{ "name": "vm", "running": true, "memory": "4GiB", "disk": "20GiB",
                   "labels": {{ "locket": "{}" }}, "displays": [] }}]"#,
            infrastructure::owner(&home)
        ))
        .expect("`list --json`");
        let [held] = <[_; 1]>::try_from(held(listed, &home)).expect("one guest");
        let stated = guest("vm", r#"{ memory = "4096MiB", disk = "20 GiB" }"#);
        assert_eq!(
            resource(&as_stated(&held.thing, &stated)),
            resource(&stated)
        );
        let larger = guest("vm", r#"{ memory = "8GiB", disk = "20GiB" }"#);
        assert_ne!(
            resource(&as_stated(&held.thing, &larger)),
            resource(&larger)
        );
    }
}
