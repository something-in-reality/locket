//! A Mac's guests in the directory the provider is granted: a guest's settings, what the provider
//! made each as, which of them the locket made, and how a plan shows each.
//!
//! A guest's own directory, `<host>/`, holds its disk, [`DISK`], which the Mac's hypervisor boots
//! once it exists, and [`MADE`], what the provider made it as, which names the locket as its owner. A
//! disk is written beside its place, as [`PART`], and renamed there once whole, so the hypervisor
//! never boots part of one.

use bytesize::ByteSize;
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::machine::{KIND, Machine, Platform, Ports};
use locket::schema::{Error, Result};
use provider::Held;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};

/// The file of a guest's disk in its directory.
pub(crate) const DISK: &str = "disk.raw";

/// The file a guest's disk is written to before it is renamed [`DISK`].
pub(crate) const PART: &str = "disk.raw.part";

/// The file of what the provider made a guest as, in its directory.
pub(crate) const MADE: &str = "locket.json";

/// A guest's settings: the table `locket.toml` states under `hypervisor`, less its `account`,
/// the Mac it runs on: its memory, the size its disk grows to, and whether it runs virtual
/// machines of its own. A field it does not know is refused.
///
/// ```toml
/// machine = { hypervisor = { account = "laptop", memory = "12GiB", disk = "200GiB" } }
/// ```
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct Settings {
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
    let what = format!("guest `{}`", machine.host);
    let settings: Settings = provider::table(&what, &machine.settings)?;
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
    /// The owner: the locket that made it.
    pub(crate) owner: String,
    pub(crate) platform: Platform,
    /// Its table of settings, as it was stated.
    pub(crate) settings: String,
    /// The file name of the image its disk was made from.
    pub(crate) image: String,
    pub(crate) ports: Ports,
}

impl Made {
    /// Returns what `machine` is made as, by the locket `owner` names.
    pub(crate) fn of(machine: &Machine, owner: &str) -> Made {
        Made {
            owner: owner.to_owned(),
            platform: machine.platform,
            settings: machine.settings.clone(),
            image: machine.image.clone(),
            ports: machine.ports.clone(),
        }
    }

    /// Returns the machine of `host` made as this: with no credential, which leaves the
    /// process that makes it only inside the guest.
    pub(crate) fn machine(self, host: String) -> Machine {
        Machine {
            host,
            platform: self.platform,
            settings: self.settings,
            image: self.image,
            credential: Vec::new(),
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

/// Checks that the Mac may run `stated`.
///
/// # Errors
///
/// [`Error::Reject`] for a stated guest whose name is no directory's ([`name`]), whose settings
/// are out of their grammar ([`settings`]), or of a platform other than `aarch64-linux`.
pub(crate) fn check(stated: &[Machine]) -> Result<()> {
    for machine in stated {
        name(&machine.host)?;
        settings(machine)?;
        if machine.platform != Platform::Aarch64Linux {
            return Err(Error::Reject(format!(
                "guest `{}` is `{}`, and a Mac's guests are `aarch64-linux`",
                machine.host, machine.platform
            )));
        }
    }
    Ok(())
}

/// Returns whether the locket `locket` made the guest of `found`: what it was made as holds the
/// locket as its owner.
pub(crate) fn ours(found: &Found, locket: &Id<Locket>) -> bool {
    (found.made.as_ref()).is_some_and(|made| provider::is_owner(&made.owner, locket))
}

/// Returns the guests of `found`, each with whether the locket `locket` made it: each whose
/// directory holds a disk and its owner, as it was made, and each directory without its owner,
/// which no guest of the locket's may take. A directory the locket owned that holds no disk is
/// a guest half made, which a plan makes again.
pub(crate) fn held(found: &[Found], locket: &Id<Locket>) -> Vec<Held<Machine>> {
    let held = found.iter().filter_map(|found| {
        if ours(found, locket) {
            let made = found.made.clone()?.machine(found.host.clone());
            return found.disk.then(|| Held::owned(made));
        }
        Some(Held {
            thing: unowned(&found.host),
            owned: false,
        })
    });
    held.collect()
}

/// Returns the guest of a directory `host` the locket does not own, as a plan names it.
fn unowned(host: &str) -> Machine {
    Machine {
        host: host.to_owned(),
        platform: Platform::Aarch64Linux,
        settings: String::new(),
        image: String::new(),
        credential: Vec::new(),
        ports: Ports {
            tcp: Vec::new(),
            udp: Vec::new(),
        },
    }
}

/// Returns `machine` as a plan shows it: the kind `machine`, its host, and its platform and its
/// table of settings as stated.
pub(crate) fn resource(machine: &Machine) -> Resource {
    Resource {
        kind: KIND.to_owned(),
        name: machine.host.clone(),
        state: format!("{} {}", machine.platform, machine.settings),
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::provider::Change;

    use super::*;
    use crate::guests::Guests;

    /// The settings of the guests of the tests.
    const SETTINGS: &str = r#"{ memory = "8GiB", disk = "64GiB" }"#;

    /// Returns the changes that make the Mac, whose guests' directories are `found`, run
    /// `stated`, for the locket `locket`.
    fn plan(stated: Vec<Machine>, found: &[Found], locket: &Id<Locket>) -> Result<Vec<Change>> {
        check(&stated)?;
        provider::changes::<Guests>(&stated, held(found, locket))
    }

    fn machine(host: &str, platform: Platform) -> Machine {
        Machine {
            host: host.into(),
            platform,
            settings: SETTINGS.into(),
            image: "aarch64-linux.raw.zst".into(),
            credential: b"credential".to_vec(),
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
        provider::owner(&id)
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
        let (home, work) = (provider::owner(&home()), work());
        let found = [
            found("dev", Some(&home), true),
            found("old", Some(&home), true),
            found("half", Some(&home), false),
            found("work", Some(&work), true),
        ];
        let mut dev = machine("dev", Platform::Aarch64Linux);
        dev.settings = r#"{ memory = "16GiB", disk = "64GiB" }"#.into();
        let new = machine("new", Platform::Aarch64Linux);
        let half = machine("half", Platform::Aarch64Linux);
        let mut old = machine("old", Platform::Aarch64Linux);
        old.credential.clear();
        assert_eq!(
            plan(vec![dev, new.clone(), half.clone()], &found, &self::home()),
            Ok(vec![
                Change::Create(resource(&new)),
                Change::Create(resource(&half)),
                Change::Delete(resource(&old))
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

    // A guest's table states its memory of at least the minimum and its disk, sizes with their
    // units, and nothing else; a guest out of the grammar is refused by the plan.
    #[test]
    fn a_guest_s_table_is_read_in_its_grammar() {
        let stated = machine("dev", Platform::Aarch64Linux);
        let read = settings(&stated).expect("the settings");
        assert_eq!(
            (read.memory, read.disk),
            (ByteSize::gib(8), ByteSize::gib(64))
        );
        assert!(!read.nested_virtualization);
        for refused in [
            r#"{ memory = "8GiB" }"#,
            r#"{ memory = "8GiB", disk = "64GiB", cpus = 4 }"#,
            r#"{ memory = "1GiB", disk = "64GiB" }"#,
            r#"{ memory = "eight", disk = "64GiB" }"#,
            r#"{ host = "laptop", memory = "8GiB", disk = "64GiB" }"#,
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
            &provider::owner(&home()),
        );
        let json = serde_json::to_value(&made).expect("JSON");
        assert!(json.get("credential").is_none(), "{json}");
        assert_eq!(
            serde_json::from_value::<Made>(json)
                .expect("JSON")
                .machine("dev".into())
                .credential,
            b""
        );
    }
}
