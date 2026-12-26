//! What a host's controller and the program `locket-trial` tell each other of a switch to another system, as
//! files of JSON in the controller's folder. Each file has one writer.
//!
//! In a switch in place the program is the old system's, and the controller the new one's. So each reads what another
//! release wrote: it passes over a field that it does not know, and one that is missing is as it was before there was
//! one.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::nix::StorePath;

/// The controller's file with what it asks for, an [`Asked`].
pub const ASKED: &str = "asked";

/// The controller's file with the system in which it was answered by another host, a [`StorePath`].
pub const ANSWERED: &str = "answered";

/// The program's file with the last switch, a [`Trial`].
pub const SWITCH: &str = "switch";

/// The program's file with the system that the host last kept, as its path alone.
pub const KEPT: &str = "kept";

/// The system that a host is to switch to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    /// The serial of the declaration that names it.
    pub serial: u64,
    pub system: StorePath,
    /// Whether the host restarts into it.
    #[serde(default)]
    pub restarts: bool,
}

/// A switch, from when it begins until another does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trial {
    #[serde(flatten)]
    pub asked: Asked,
    /// The system to which the host goes back.
    pub from: StorePath,
    pub stage: Stage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// Nothing has changed yet.
    Begun,
    Activating,
    /// The host runs the system, and another host has yet to answer it.
    Waiting,
    /// The host boots the system from now on, and restarts into it. Another host has yet to answer it.
    Restarting,
    /// Another host has answered, and the host is to boot the system from now on, unless that failed so far, for
    /// this reason.
    Keeping(Option<String>),
    /// The host goes back, for this reason.
    Reverting(String),
    /// The host keeps the system, or went back for this reason.
    Ended(Option<String>),
    /// One that this release does not know.
    #[serde(untagged)]
    Other(Value),
}

/// How the switch goes that a controller asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Told {
    /// It is the program's turn.
    Wait,
    /// The host runs the system, and the program waits until another host has answered.
    Answer,
    Kept,
    /// The host runs the system and was answered, and would boot the one before, for this reason. The program tries
    /// again.
    Unwritten(String),
    GaveUp(String),
}

impl Asked {
    /// Returns whether both ask for the same.
    #[must_use]
    pub fn is(&self, other: &Asked) -> bool {
        (self.serial, &self.system) == (other.serial, &other.system)
    }

    /// Returns how the switch goes that this asks for, where `trial` is the last one of the host, which runs `runs` and
    /// boots `boots`.
    #[must_use]
    pub fn told(&self, trial: Option<&Trial>, runs: &StorePath, boots: &StorePath) -> Told {
        let Some(trial) = trial.filter(|trial| trial.asked.is(self)) else {
            return Told::Wait;
        };
        match &trial.stage {
            Stage::Waiting | Stage::Restarting if *runs == self.system => Told::Answer,
            Stage::Ended(None) if [runs, boots] == [&self.system; 2] => Told::Kept,
            Stage::Ended(Some(why)) => Told::GaveUp(why.clone()),
            Stage::Keeping(Some(why)) => Told::Unwritten(why.clone()),
            _ => Told::Wait,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use expect_test::expect_file;
    use serde_json::json;

    use super::*;
    use crate::test::path;

    fn trial(stage: Stage) -> Trial {
        Trial {
            asked: Asked {
                serial: 7,
                system: path("new"),
                restarts: true,
            },
            from: path("old"),
            stage,
        }
    }

    fn saved() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("trials")
    }

    /// `current.json` is of this release: `UPDATE_EXPECT=1` writes it, and the release has a copy of it by the name of
    /// its version, which no later one changes.
    #[test]
    fn the_files_of_each_release_are_read() {
        let why = || "no space left on device".to_owned();
        let stages = [
            Stage::Begun,
            Stage::Activating,
            Stage::Waiting,
            Stage::Restarting,
            Stage::Keeping(None),
            Stage::Keeping(Some(why())),
            Stage::Reverting(why()),
            Stage::Ended(None),
            Stage::Ended(Some(why())),
        ];
        let switches = stages.map(trial);
        let files = json!({
            ASKED: switches[0].asked,
            ANSWERED: path("new"),
            SWITCH: switches,
        });
        let files = serde_json::to_string_pretty(&files).expect("JSON");
        expect_file![saved().join("current.json")].assert_eq(&format!("{files}\n"));
        for file in std::fs::read_dir(saved()).expect("a directory") {
            let file = std::fs::read(file.expect("a file").path()).expect("it is read");
            let mut files: Value = serde_json::from_slice(&file).expect("JSON");
            let asked: Asked = read(files[ASKED].take());
            let answered: StorePath = read(files[ANSWERED].take());
            assert_eq!(asked.system, answered);
            for switch in files[SWITCH].as_array().expect("each stage") {
                let trial: Trial = read(switch.clone());
                assert!(!matches!(trial.stage, Stage::Other(_)), "{trial:?}");
            }
        }
    }

    fn read<T: serde::de::DeserializeOwned>(value: Value) -> T {
        serde_json::from_value(value).expect("it is read")
    }

    #[test]
    fn the_next_release_may_say_more_or_less() {
        let whole = trial(Stage::Waiting);
        let mut more = serde_json::to_value(&whole).expect("JSON");
        more["reason"] = json!("a field of the next release");
        more["stage"] = json!({ "checking": 7 });
        let read: Trial = read(more.clone());
        assert_eq!(read.stage, Stage::Other(json!({ "checking": 7 })));
        // The program of this release drops the field, and it is still the switch that was asked for.
        let mut less = more;
        let fields = less.as_object_mut().expect("an object");
        fields.remove("restarts");
        fields.insert("stage".to_owned(), json!("waiting"));
        let read: Trial = self::read(less);
        assert_ne!(read.asked, whole.asked);
        assert_eq!(
            whole.asked.told(Some(&read), &path("new"), &path("old")),
            Told::Answer
        );
    }

    #[test]
    fn only_what_was_asked_for_and_runs_is_kept() {
        let asked = trial(Stage::Begun).asked;
        let told = |stage, runs, boots| asked.told(Some(&trial(stage)), &path(runs), &path(boots));
        assert_eq!(told(Stage::Ended(None), "new", "new"), Told::Kept);
        // A person put the host back, or it booted the entry before. The program tries again.
        assert_eq!(told(Stage::Ended(None), "old", "new"), Told::Wait);
        assert_eq!(told(Stage::Ended(None), "new", "old"), Told::Wait);
        assert_eq!(told(Stage::Waiting, "new", "old"), Told::Answer);
        assert_eq!(told(Stage::Restarting, "old", "new"), Told::Wait);
        let newer = Asked {
            serial: 8,
            ..asked.clone()
        };
        let ended = trial(Stage::Ended(None));
        assert_eq!(
            newer.told(Some(&ended), &path("new"), &path("new")),
            Told::Wait
        );
    }
}
