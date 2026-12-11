//! A Mac's guests in the directory the provider is granted: a guest's settings, what the provider
//! made each as, which of them the locket made, and how a plan shows each.
//!
//! A guest's own directory, `<host>/`, holds its disk, [`DISK`], which the Mac's hypervisor boots
//! once it exists; its credential, [`CREDENTIAL`], which the hypervisor passes the guest as systemd's
//! credential `locket` in an SMBIOS type 11 string; and [`MADE`], what the provider made it as,
//! which names the locket as its owner. The credential is written before the disk, and a disk is
//! written beside its place, as [`PART`], and renamed there once whole, so the hypervisor never
//! boots part of one.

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

/// The file of a guest's credential, in its directory.
pub(crate) const CREDENTIAL: &str = "credential";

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
