//! A Mac's guests in the directory the provider is granted: a guest's settings, what the provider
//! made each as, which of them the locket made, and the plan.
//!
//! A guest's own directory, `<host>/`, holds its disk, [`DISK`], which the Mac's hypervisor boots
//! once it exists, and [`MADE`], what the provider made it as, which marks it as the locket's. A
//! disk is written beside its place, as [`PART`], and renamed there once whole, so the hypervisor
//! never boots part of one.

use bytesize::ByteSize;
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::machine::{Change, Machine, Platform, Ports};
use locket::schema::{Error, Name, Result};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

/// The file of a guest's disk in its directory.
pub(crate) const DISK: &str = "disk.raw";

/// The file a guest's disk is written to before it is renamed [`DISK`].
pub(crate) const PART: &str = "disk.raw.part";

/// The file of what the provider made a guest as, in its directory.
pub(crate) const MADE: &str = "locket.json";

/// A guest's settings: the table `locket.toml` states under `hypervisor`, its Mac, its memory,
/// the size its disk grows to, and whether it runs virtual machines of its own. A field it does
/// not know is refused.
///
/// ```toml
/// machine = { hypervisor = { host = "laptop", memory = "12GiB", disk = "200GiB" } }
/// ```
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Settings {
    /// The Mac it runs on, a host of the locket.
    pub(crate) host: Name,
    /// Its memory, at least [`Settings::MINIMUM_MEMORY`].
    #[serde_as(as = "DisplayFromStr")]
    pub(crate) memory: ByteSize,
    /// The size its disk grows to.
    #[serde_as(as = "DisplayFromStr")]
    pub(crate) disk: ByteSize,
    /// Whether it runs virtual machines of its own; `false` where it is not stated.
    #[serde(default)]
    pub(crate) nested_virtualization: bool,
}

impl Settings {
    /// The least memory the Mac's hypervisor starts a guest with.
    pub(crate) const MINIMUM_MEMORY: ByteSize = ByteSize::gib(2);
}

/// Returns `machine`'s settings.
///
/// # Errors
///
/// [`Error::Reject`] where its table is out of the grammar of [`Settings`], or states memory
/// below [`Settings::MINIMUM_MEMORY`].
pub(crate) fn settings(machine: &Machine) -> Result<Settings> {
    let settings: Settings = provider::settings(machine)?;
    if settings.memory < Settings::MINIMUM_MEMORY {
        return Err(Error::Reject(format!(
            "guest `{}` states memory {}, below the {} a guest starts with",
            machine.host,
            settings.memory,
            Settings::MINIMUM_MEMORY
        )));
    }
    Ok(settings)
}

/// What the provider made a guest as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Made {
    /// The mark of the locket that made it.
    pub(crate) mark: String,
    pub(crate) platform: Platform,
    /// Its table of settings, as it was stated.
    pub(crate) settings: String,
    /// The file name of the image its disk was made from.
    pub(crate) image: String,
    pub(crate) ports: Ports,
}

impl Made {
    /// Returns what `machine` is made as, by the locket marked `mark`.
    pub(crate) fn of(machine: &Machine, mark: &str) -> Made {
        Made {
            mark: mark.to_owned(),
            platform: machine.platform,
            settings: machine.settings.clone(),
            image: machine.image.clone(),
            ports: machine.ports.clone(),
        }
    }

    /// Returns the machine of `host` made as this: with no credential, which leaves the
    /// process that makes it only inside the guest, and no address.
    pub(crate) fn machine(self, host: String) -> Machine {
        Machine {
            host,
            platform: self.platform,
            settings: self.settings,
            image: self.image,
            credential: Vec::new(),
            addresses: Vec::new(),
            ports: self.ports,
        }
    }
}

/// A guest's directory, as it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// The directory's name: the guest's host.
    pub(crate) host: String,
    /// What its [`MADE`] holds, where it holds what a provider made a guest as.
    pub(crate) made: Option<Made>,
    /// Whether it holds a [`DISK`].
    pub(crate) disk: bool,
}

/// Checks that `host` names a directory of the guests' own.
///
/// # Errors
///
/// [`Error::Reject`] where it is empty, begins with `.`, or holds `/` or NUL.
pub(crate) fn name(host: &str) -> Result<()> {
    if host.is_empty() || host.starts_with('.') || host.contains(['/', '\0']) {
        return Err(Error::Reject(format!("`{host}` names no guest")));
    }
    Ok(())
}

/// Returns the changes that make the Mac, whose guests' directories are `found`, run `stated`,
/// for the locket `locket`.
///
/// The guests the locket made are those whose directory holds a disk and its mark. A guest is
/// made once; what it runs, and how much of the Mac, its systems decide, and nothing stands
/// before its ports on its Mac, so a guest held is left whatever is stated of it.
///
/// # Errors
///
/// [`Error::Reject`] for a stated guest whose settings are out of their grammar ([`settings`]),
/// of a platform other than `aarch64-linux`, or whose directory is held without the locket's
/// mark.
pub(crate) fn plan(
    stated: Vec<Machine>,
    found: &[Found],
    locket: &Id<Locket>,
) -> Result<Vec<Change>> {
    for machine in &stated {
        name(&machine.host)?;
        settings(machine)?;
        if machine.platform != Platform::Aarch64Linux {
            return Err(Error::Reject(format!(
                "guest `{}` is `{}`, and a Mac's guests are `aarch64-linux`",
                machine.host, machine.platform
            )));
        }
    }
    provider::unmarked(&stated, |machine| {
        let unmarked = found
            .iter()
            .any(|found| found.host == machine.host && !ours(found, locket));
        unmarked.then(|| format!("guest `{}`", machine.host))
    })?;
    Ok(provider::diff(
        stated,
        held(found, locket),
        |machine| machine.host.clone(),
        |_, _| true,
    ))
}

/// Returns whether the locket `locket` made the guest of `found`: what it was made as holds the
/// locket's mark.
pub(crate) fn ours(found: &Found, locket: &Id<Locket>) -> bool {
    (found.made.as_ref()).is_some_and(|made| provider::is_mark(&made.mark, locket))
}

/// Returns the guests of `found` the locket `locket` made: each whose directory holds a disk and
/// its mark, as it was made.
pub(crate) fn held(found: &[Found], locket: &Id<Locket>) -> Vec<Machine> {
    let held = found
        .iter()
        .filter(|found| found.disk && ours(found, locket));
    held.filter_map(|found| Some(found.made.clone()?.machine(found.host.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The settings of the guests of the tests.
    const SETTINGS: &str = r#"{ host = "laptop", memory = "8GiB", disk = "64GiB" }"#;

    fn machine(host: &str, platform: Platform) -> Machine {
        Machine {
            host: host.into(),
            platform,
            settings: SETTINGS.into(),
            image: "aarch64-linux.raw.zst".into(),
            credential: b"credential".to_vec(),
            addresses: Vec::new(),
            ports: Ports {
                tcp: vec![22],
                udp: Vec::new(),
            },
        }
    }

    /// Returns the id of the locket `home`: RFC 8032's first public key.
    fn home() -> Id<Locket> {
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .expect("RFC 8032's public key")
    }

    /// Returns the mark of the locket `work`, whose id is RFC 8032's second public key.
    fn work() -> String {
        let id: Id<Locket> = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"
            .parse()
            .expect("RFC 8032's public key");
        provider::mark(&id)
    }

    fn found(host: &str, mark: Option<&str>, disk: bool) -> Found {
        let made = mark.map(|mark| Made::of(&machine(host, Platform::Aarch64Linux), mark));
        Found {
            host: host.into(),
            made,
            disk,
        }
    }

    // A guest stated and not held is made, one held and not stated deleted, and one held is
    // left whatever its settings; a guest half made by the locket is made again.
    #[test]
    fn a_plan_makes_and_deletes_the_lockets_guests() {
        let (home, work) = (provider::mark(&home()), work());
        let found = [
            found("dev", Some(&home), true),
            found("old", Some(&home), true),
            found("half", Some(&home), false),
            found("work", Some(&work), true),
        ];
        let mut dev = machine("dev", Platform::Aarch64Linux);
        dev.settings = r#"{ host = "laptop", memory = "16GiB", disk = "64GiB" }"#.into();
        let new = machine("new", Platform::Aarch64Linux);
        let half = machine("half", Platform::Aarch64Linux);
        let mut old = machine("old", Platform::Aarch64Linux);
        old.credential.clear();
        assert_eq!(
            plan(vec![dev, new.clone(), half.clone()], &found, &self::home()),
            Ok(vec![
                Change::Create(new),
                Change::Create(half),
                Change::Delete(old)
            ])
        );
    }

    // A stated guest whose directory holds another locket's mark, or none, is refused, as is one
    // of a platform a Mac's guests are not.
    #[test]
    fn a_plan_refuses_a_guest_held_unmarked() {
        let work = work();
        for mark in [Some(work.as_str()), Some("locket home"), None] {
            let found = [found("dev", mark, true)];
            let refused = plan(
                vec![machine("dev", Platform::Aarch64Linux)],
                &found,
                &home(),
            );
            assert!(matches!(refused, Err(Error::Reject(_))));
        }
        let refused = plan(vec![machine("pc", Platform::X8664Linux)], &[], &home());
        assert!(matches!(refused, Err(Error::Reject(_))));
        let refused = plan(
            vec![machine("../etc", Platform::Aarch64Linux)],
            &[],
            &home(),
        );
        assert!(matches!(refused, Err(Error::Reject(_))));
    }

    // A guest's table states its Mac, its memory of at least the minimum, and its disk, sizes
    // with their units, and nothing else; a guest out of the grammar is refused by the plan.
    #[test]
    fn a_guest_s_table_is_read_in_its_grammar() {
        let stated = machine("dev", Platform::Aarch64Linux);
        let read = settings(&stated).expect("the settings");
        assert_eq!(read.host, Name::from_static("laptop"));
        assert_eq!(
            (read.memory, read.disk),
            (ByteSize::gib(8), ByteSize::gib(64))
        );
        assert!(!read.nested_virtualization);
        for refused in [
            r#"{ host = "laptop", memory = "8GiB" }"#,
            r#"{ host = "laptop", memory = "8GiB", disk = "64GiB", cpus = 4 }"#,
            r#"{ host = "laptop", memory = "1GiB", disk = "64GiB" }"#,
            r#"{ host = "laptop", memory = "eight", disk = "64GiB" }"#,
            r#"{ host = "Laptop!", memory = "8GiB", disk = "64GiB" }"#,
        ] {
            let machine = Machine {
                settings: refused.into(),
                ..stated.clone()
            };
            let read = settings(&machine);
            assert!(matches!(read, Err(Error::Reject(_))), "{refused}: {read:?}");
            let planned = plan(vec![machine], &[], &home());
            assert!(matches!(planned, Err(Error::Reject(_))), "{refused}");
        }
    }

    #[test]
    fn what_a_guest_is_made_as_holds_no_credential() {
        let made = Made::of(
            &machine("dev", Platform::Aarch64Linux),
            &provider::mark(&home()),
        );
        let json = serde_json::to_string(&made).expect("JSON");
        assert!(!json.contains("credential"), "{json}");
        assert_eq!(
            serde_json::from_str::<Made>(&json)
                .expect("JSON")
                .machine("dev".into())
                .credential,
            b""
        );
    }
}
