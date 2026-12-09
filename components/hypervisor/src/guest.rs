//! A Mac's guests in the directory the provider is granted: what the provider made each as, which
//! of them the locket made, and the plan.
//!
//! A guest's own directory, `<host>/`, holds its disk, [`DISK`], which the Mac's hypervisor boots
//! once it exists, and [`MADE`], what the provider made it as, which marks it as the locket's. A
//! disk is written beside its place, as [`PART`], and renamed there once whole, so the hypervisor
//! never boots part of one.

use std::collections::BTreeMap;

use locket::schema::declaration::Platform;
use locket::schema::provider::{Change, Machine, Ports};
use locket::schema::{Error, Result};
use serde::{Deserialize, Serialize};

/// The file of a guest's disk in its directory.
pub(crate) const DISK: &str = "disk.raw";

/// The file a guest's disk is written to before it is renamed [`DISK`].
pub(crate) const PART: &str = "disk.raw.part";

/// The file of what the provider made a guest as, in its directory.
pub(crate) const MADE: &str = "locket.json";

/// What the provider made a guest as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Made {
    /// The mark of the locket that made it.
    pub(crate) mark: String,
    pub(crate) platform: Platform,
    pub(crate) settings: BTreeMap<String, String>,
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
/// for the locket marked `mark`.
///
/// The guests the locket made are those whose directory holds a disk and its mark. A guest is
/// made once; what it runs, and how much of the Mac, its systems decide, and nothing stands
/// before its ports on its Mac, so a guest held is left whatever is stated of it.
///
/// # Errors
///
/// [`Error::Reject`] for a stated guest of a platform other than `aarch64-linux`, or one whose
/// directory is held without the locket's mark.
pub(crate) fn plan(
    stated: Vec<Machine>,
    found: &[Found],
    mark: &str,
) -> Result<Vec<Change<Machine>>> {
    for machine in &stated {
        name(&machine.host)?;
        if machine.platform != Platform::Aarch64Linux {
            return Err(Error::Reject(format!(
                "guest `{}` is `{}`, and a Mac's guests are `aarch64-linux`",
                machine.host,
                machine.platform.as_str()
            )));
        }
    }
    let ours = |found: &Found| found.made.as_ref().is_some_and(|made| made.mark == mark);
    provider::unmarked(&stated, |machine| {
        let unmarked = found
            .iter()
            .any(|found| found.host == machine.host && !ours(found));
        unmarked.then(|| format!("guest `{}`", machine.host))
    })?;
    Ok(provider::diff(
        stated,
        held(found, mark),
        |machine| machine.host.clone(),
        |_, _| true,
    ))
}

/// Returns the guests of `found` the locket marked `mark` made: each whose directory holds a
/// disk and its mark, as it was made.
pub(crate) fn held(found: &[Found], mark: &str) -> Vec<Machine> {
    let ours =
        |found: &&Found| found.disk && found.made.as_ref().is_some_and(|made| made.mark == mark);
    let held = found.iter().filter(ours);
    held.filter_map(|found| Some(found.made.clone()?.machine(found.host.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(host: &str, platform: Platform) -> Machine {
        Machine {
            host: host.into(),
            platform,
            settings: BTreeMap::from([("memory".into(), "8GiB".into())]),
            image: "aarch64-linux.raw.zst".into(),
            credential: b"credential".to_vec(),
            addresses: Vec::new(),
            ports: Ports {
                tcp: vec![22],
                udp: Vec::new(),
            },
        }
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
        let found = [
            found("dev", Some("locket home"), true),
            found("old", Some("locket home"), true),
            found("half", Some("locket home"), false),
            found("work", Some("locket work"), true),
        ];
        let mut dev = machine("dev", Platform::Aarch64Linux);
        dev.settings.clear();
        let new = machine("new", Platform::Aarch64Linux);
        let half = machine("half", Platform::Aarch64Linux);
        let mut old = machine("old", Platform::Aarch64Linux);
        old.credential.clear();
        assert_eq!(
            plan(vec![dev, new.clone(), half.clone()], &found, "locket home"),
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
        for mark in [Some("locket work"), None] {
            let found = [found("dev", mark, true)];
            let refused = plan(
                vec![machine("dev", Platform::Aarch64Linux)],
                &found,
                "locket home",
            );
            assert!(matches!(refused, Err(Error::Reject(_))));
        }
        let refused = plan(
            vec![machine("pc", Platform::X86_64Linux)],
            &[],
            "locket home",
        );
        assert!(matches!(refused, Err(Error::Reject(_))));
        let refused = plan(
            vec![machine("../etc", Platform::Aarch64Linux)],
            &[],
            "locket home",
        );
        assert!(matches!(refused, Err(Error::Reject(_))));
    }

    #[test]
    fn what_a_guest_is_made_as_holds_no_credential() {
        let made = Made::of(&machine("dev", Platform::Aarch64Linux), "locket home");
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
