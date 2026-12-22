//! A guest as the hypervisor defines it, the plan of a Mac's guests, and the program's arguments and
//! answers.

use std::collections::BTreeMap;

use bytesize::ByteSize;
use infrastructure::disk::CONTENTS;
use locket::schema::declaration::Image;
use locket::schema::{Error, Name, Result};
use maker::{Change, Found, Things, Whose};
use serde::{Deserialize, Serialize};

/// The label of a guest whose value is the id of the locket that made it, in z-base-32.
const LABEL: &str = "locket";

/// A guest's definition, and whether it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Guest {
    /// The limit of its memory, or `None` for the Mac's less what macOS keeps.
    pub(crate) memory: Option<ByteSize>,
    /// The size its disk has at least, or `None` for the size it was made with.
    pub(crate) disk: Option<ByteSize>,
    /// Whether it runs.
    pub(crate) running: bool,
}

/// `hosts.<host>.machine.hypervisor` less its `host`, as the declaration writes it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    memory: ByteSize,
    disk: ByteSize,
}

/// A guest that the declaration wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) guest: Guest,
    /// The image its disk is made from, if it has none.
    pub(crate) image: Image,
}

impl Wanted {
    /// Returns the guest that `settings` configure, made from `image`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] for settings that are not those of a guest.
    pub(crate) fn new(settings: &str, image: Image) -> Result<Wanted> {
        let settings: Settings = serde_json::from_str(settings)
            .map_err(|error| Error::Reject(format!("invalid settings of a guest: {error}")))?;
        let guest = Guest {
            memory: Some(settings.memory),
            disk: Some(settings.disk),
            running: true,
        };
        Ok(Wanted { guest, image })
    }
}

/// One step of a change of a guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Makes the guest `name`, with a disk made from its image, and starts it.
    Create { name: String, wanted: Wanted },
    /// Defines the guest `name` as `guest`, and starts it if it does not run.
    Define { name: String, guest: Guest },
    /// Stops the guest of this name and deletes it, with its disk.
    Delete(String),
}

/// Returns the name of the thing that is the guest `name`.
pub(crate) fn thing(name: &str) -> String {
    format!("machine {name}")
}

/// Returns the changes that turn the guests `found` into those `wanted`, by name: each that is missing
/// is made, each that differs or lacks the locket's label is defined again, and each that is not wanted is
/// deleted.
pub(crate) fn plan(wanted: &BTreeMap<Name, Wanted>, found: &Things<Guest>) -> Vec<Change<Step>> {
    let made = wanted.iter().filter_map(|(name, wanted)| {
        let (thing, name) = (thing(name.as_str()), name.to_string());
        let guest = wanted.guest.clone();
        let Some(Found { state, whose, .. }) = found.get(&thing) else {
            let wanted = wanted.clone();
            return Some(Change::to(
                thing,
                &guest,
                vec![Step::Create { name, wanted }],
            ));
        };
        if *state == guest && *whose == Whose::Ours {
            return None;
        }
        let shrinks = state.disk > guest.disk;
        let to = guest.clone();
        let change = Change::to(thing, &to, vec![Step::Define { name, guest }]);
        Some(if shrinks {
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

/// Returns the arguments of `hypervisor` that define the guest `name` as `guest`, labelled with the id
/// `locket`, and make its disk from the image on standard input if `image` is set.
pub(crate) fn apply(name: &str, guest: &Guest, locket: &str, image: bool) -> Vec<String> {
    let mut arguments = vec!["apply".to_owned(), name.to_owned(), "--json".to_owned()];
    let sizes = [("--memory", guest.memory), ("--disk", guest.disk)];
    for (option, size) in sizes {
        if let Some(size) = size {
            arguments.extend([option.to_owned(), format!("{}B", size.as_u64())]);
        }
    }
    arguments.push(format!("--label={LABEL}={locket}"));
    if image {
        arguments.extend(["--image", "-"].map(str::to_owned));
    }
    arguments
}

/// A guest as `hypervisor list --json` prints it.
#[derive(Debug, Deserialize)]
struct Listed {
    name: String,
    running: bool,
    memory: Option<ByteSize>,
    disk: Option<ByteSize>,
    labels: BTreeMap<String, String>,
}

/// Returns the guests of `list`, what `hypervisor list --json` prints. A guest labelled with the id
/// `locket` is the locket's, one with another's is not, and one without a label is nobody's yet, as is
/// one that was made before its Mac had a locket.
///
/// # Errors
///
/// Returns [`Error::Retry`] if `list` is not such a list.
pub(crate) fn listed(list: &[u8], locket: &str) -> Result<Things<Guest>> {
    let listed: Vec<Listed> = serde_json::from_slice(list)
        .map_err(|error| Error::Retry(format!("`hypervisor list` is not a list: {error}")))?;
    let guests = listed.into_iter().map(|mut guest| {
        let label = guest.labels.remove(LABEL);
        let state = Guest {
            memory: guest.memory,
            disk: guest.disk,
            running: guest.running,
        };
        let found = match label {
            Some(label) if label == locket => Found::ours(state),
            Some(_) => Found::theirs(state),
            None => Found::unmarked(state),
        };
        (thing(&guest.name), found)
    });
    Ok(guests.collect())
}

/// One change as `hypervisor apply --json` prints it.
#[derive(Debug, Deserialize)]
struct Applied {
    property: String,
    old: String,
    new: String,
    effect: String,
    reason: Option<String>,
}

/// Returns why the hypervisor refused what it was asked, if `plan`, what `hypervisor apply --json`
/// prints, refuses a change.
pub(crate) fn refusal(plan: &[u8]) -> Option<Error> {
    let changes: Vec<Applied> = serde_json::from_slice(plan).ok()?;
    let refused = changes
        .into_iter()
        .find(|change| change.effect == "refused")?;
    let Applied {
        property,
        old,
        new,
        reason,
        ..
    } = refused;
    let reason = reason.map_or_else(String::new, |reason| format!(": {reason}"));
    let refusal = format!("the hypervisor refuses {property} {old} -> {new}{reason}");
    Some(Error::Reject(refusal))
}

#[cfg(test)]
mod tests {
    use locket::schema::declaration::Digest;

    use super::*;

    /// This locket's id, and another's.
    const OURS: &str = "ours";
    const THEIRS: &str = "theirs";

    /// Returns `hosts.dev.machine.hypervisor` with `memory` and `disk`.
    fn wanted(memory: &str, disk: &str) -> BTreeMap<Name, Wanted> {
        let settings = format!(r#"{{"memory":"{memory}","disk":"{disk}"}}"#);
        let image = Image {
            url: "https://images.example.org/base.raw.zst".to_owned(),
            digest: Digest([7; 32]),
        };
        let wanted = Wanted::new(&settings, image).expect("a guest's settings");
        [("dev".parse().expect("a name"), wanted)].into()
    }

    /// Returns the guest `dev`, running, with a 12 GiB memory and a 100 GiB disk, as the hypervisor lists
    /// it with `labels`.
    fn listed(labels: &str) -> Things<Guest> {
        let list = format!(
            r#"[{{"name":"dev","running":true,"memory":"12GiB","disk":"100GiB","labels":{labels},"displays":[]}}]"#
        );
        super::listed(list.as_bytes(), OURS).expect("a list")
    }

    /// Returns the steps of the one change of `changes`.
    fn steps(changes: Vec<Change<Step>>) -> Result<Vec<Step>, String> {
        let [change] = <[_; 1]>::try_from(changes).expect("one change");
        assert_eq!(change.thing, "machine dev");
        change.steps
    }

    #[test]
    fn a_guest_that_is_as_declared_is_left_alone() {
        let found = listed(r#"{"locket":"ours"}"#);
        assert_eq!(plan(&wanted("12GiB", "100 GiB"), &found), []);
        assert_eq!(found["machine dev"].whose, Whose::Ours);
    }

    #[test]
    fn a_guest_made_before_the_locket_is_labelled_and_keeps_its_disk() {
        let found = listed("{}");
        assert_eq!(found["machine dev"].whose, Whose::Unmarked);
        let wanted = wanted("12GiB", "100GiB");
        let guest = wanted[&Name::from_static("dev")].guest.clone();
        let name = "dev".to_owned();
        assert_eq!(
            steps(plan(&wanted, &found)),
            Ok(vec![Step::Define {
                name,
                guest: guest.clone()
            }])
        );
        let expected =
            "apply dev --json --memory 12884901888B --disk 107374182400B --label=locket=ours";
        assert_eq!(apply("dev", &guest, OURS, false).join(" "), expected);
    }

    #[test]
    fn a_missing_guest_is_made_from_its_image() {
        let wanted = wanted("12GiB", "100GiB");
        let made = steps(plan(&wanted, &Things::new())).expect("steps");
        let name = "dev".to_owned();
        let wanted = wanted[&Name::from_static("dev")].clone();
        assert!(
            apply("dev", &wanted.guest, OURS, true)
                .ends_with(&["--image".to_owned(), "-".to_owned()])
        );
        assert_eq!(made, [Step::Create { name, wanted }]);
    }

    #[test]
    fn a_guests_disk_grows_and_does_not_shrink() {
        let found = listed(r#"{"locket":"ours"}"#);
        assert!(steps(plan(&wanted("8GiB", "200GiB"), &found)).is_ok());
        assert!(steps(plan(&wanted("12GiB", "50GiB"), &found)).is_err());
    }

    #[test]
    fn a_guest_that_is_no_longer_declared_is_deleted() {
        let found = listed(r#"{"locket":"ours"}"#);
        let changes = plan(&BTreeMap::new(), &found);
        assert_eq!(changes[0].loses.as_deref(), Some(CONTENTS));
        let deleted = steps(changes);
        assert_eq!(deleted, Ok(vec![Step::Delete("dev".to_owned())]));
    }

    #[test]
    fn a_guest_of_another_locket_is_its_own() {
        let found = listed(&format!(r#"{{"locket":"{THEIRS}"}}"#));
        assert_eq!(found["machine dev"].whose, Whose::Theirs);
        // Even one as declared is no guest of this locket's, so its change is there to be refused.
        assert_eq!(plan(&wanted("12GiB", "100GiB"), &found).len(), 1);
    }

    #[test]
    fn a_change_that_the_hypervisor_refuses_says_why() {
        let plan = br#"[{"property":"memory","old":"none","new":"1GiB","effect":"refused","reason":"below the minimum 2GiB"}]"#;
        let expected = "the hypervisor refuses memory none -> 1GiB: below the minimum 2GiB";
        assert_eq!(refusal(plan), Some(Error::Reject(expected.to_owned())));
        let applied = br#"[{"property":"name","old":"none","new":"dev","effect":"starts"}]"#;
        assert_eq!(refusal(applied), None);
        assert_eq!(refusal(b""), None);
    }
}
