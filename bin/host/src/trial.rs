//! [`Trial`]: the record of a switch under way, in the state directory, where a reboot keeps it.
//!
//! Converge records the trial once it has started the switch, the switch acts on what it reads
//! there, and the host's process settles it. The switch runs the belmont that was running and
//! the process that confirms may run the target's, so the trial is a format two belmonts read:
//! each reads its own version and the one before, and settles a trial the way its version is
//! settled ([`Trial::previous`]). Converge records it at the version the target's belmont reads.

use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result};
use identity::Format;
use nix::{StorePath, System};
use protocol::Status;
use serde::{Deserialize, Serialize};

/// The file in the state directory that holds the trial.
const FILE: &str = "trial";

/// The longest converge takes to record the trial of the switch it started.
const RECORD: Duration = Duration::from_secs(10);

/// How often a switch reads the trial for its next phase, and converge asks whether the switch
/// still runs.
pub(crate) const POLL: Duration = Duration::from_millis(500);

/// The failure of a trial that was confirmed, and whose host then runs another system.
const UNCOMMITTED: &str = "the system was confirmed, and the switch did not commit it";

/// A switch's trial of a system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Trial {
    /// The system the switch tries.
    pub(crate) system: System,
    /// How far the trial has come.
    pub(crate) phase: Phase,
    /// Whether the trial is recorded at the version before, [`v2`], which a belmont up to 0.56
    /// writes and reads. Its confirmation is its removal, and its switch reloads the host's
    /// process once, after it activates the system. A trial of this version is confirmed by
    /// recording it as [`Phase::Confirmed`], and its switch reloads the process again once it
    /// has committed.
    #[serde(skip)]
    pub(crate) previous: bool,
}

/// How far a trial has come.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Phase {
    /// The switch waits for the host's process to confirm the system. A reboot leaves the trial
    /// so.
    Unconfirmed,
    /// The host's process reached the log while it ran the system. The switch commits on reading
    /// it.
    Confirmed,
    /// The switch failed, with this error.
    Failed(String),
}

impl Format for Trial {
    const NAME: &'static str = "a trial";
    const VERSION: u32 = 3;

    fn encode_previous(&self) -> Vec<u8> {
        Status::from(self).encode()
    }

    fn decode_previous(bytes: &[u8]) -> identity::Result<Self> {
        Status::decode(bytes).map(Trial::from)
    }
}

impl Trial {
    /// Returns the unconfirmed trial of `system`, recorded at the version before when `previous`.
    pub(crate) fn new(system: System, previous: bool) -> Self {
        Trial {
            system,
            phase: Phase::Unconfirmed,
            previous,
        }
    }

    /// Returns this trial in `phase`.
    pub(crate) fn with(&self, phase: Phase) -> Self {
        Trial {
            phase,
            ..self.clone()
        }
    }

    /// Returns the failed `Status` of a trial whose switch ended without committing its system:
    /// the switch's own failure, that it did not complete, or that the system was confirmed and
    /// not committed.
    pub(crate) fn failure(&self) -> Status {
        let error = match &self.phase {
            Phase::Unconfirmed => v2::INCOMPLETE,
            Phase::Confirmed => UNCOMMITTED,
            Phase::Failed(error) => error,
        };
        Status::new(self.system.clone(), Err(error.to_owned()))
    }

    /// Returns the trial's bytes at the version it is recorded at.
    fn encoded(&self) -> Vec<u8> {
        if self.previous {
            self.encode_previous()
        } else {
            self.encode()
        }
    }
}

/// The version of the trial before [`Trial`]'s own, which belmont wrote up to 0.56: a failed
/// `Status` of the system, at that format's second version. Its error is the switch's failure,
/// or [`INCOMPLETE`] while the trial is unconfirmed.
pub(crate) mod v2 {
    use protocol::Status;

    use super::{Phase, Trial};

    /// The error of an unconfirmed trial: the failure a reboot during the trial leaves.
    pub(crate) const INCOMPLETE: &str = "the switch did not complete";

    impl From<Status> for Trial {
        /// Returns the trial `status` records: unconfirmed, or failed with its error.
        fn from(status: Status) -> Self {
            let phase = match status.result {
                Ok(()) => Phase::Confirmed,
                Err(error) if error == INCOMPLETE => Phase::Unconfirmed,
                Err(error) => Phase::Failed(error),
            };
            Trial {
                system: status.system,
                phase,
                previous: true,
            }
        }
    }

    impl From<&Trial> for Status {
        /// Returns the `Status` the version before records of `trial`.
        fn from(trial: &Trial) -> Self {
            let result = match &trial.phase {
                Phase::Unconfirmed => Err(INCOMPLETE.to_owned()),
                Phase::Confirmed => Ok(()),
                Phase::Failed(error) => Err(error.clone()),
            };
            Status::new(trial.system.clone(), result)
        }
    }
}

/// Returns the bytes of the trial `state` records, if any.
///
/// # Errors
///
/// The file failing to read.
pub(crate) fn read(state: &Path) -> Result<Option<Vec<u8>>> {
    match fs_err::read(state.join(FILE)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Returns the trial `state` records, if any.
///
/// # Errors
///
/// The file failing to read or to decode.
pub(crate) fn recorded(state: &Path) -> Result<Option<Trial>> {
    let bytes = read(state)?;
    Ok(bytes.as_deref().map(Trial::decode).transpose()?)
}

/// Returns the unconfirmed trial of `system` once `state` records it, within [`RECORD`]: the
/// record converge writes once it has started the switch. Whatever an earlier switch left there,
/// converge replaces.
///
/// # Errors
///
/// No such trial within [`RECORD`].
pub(crate) async fn unconfirmed(state: &Path, system: &StorePath) -> Result<Trial> {
    let waited = async {
        loop {
            let found = recorded(state).ok().flatten();
            let unconfirmed = |trial: &Trial| {
                trial.system.store_path() == system && trial.phase == Phase::Unconfirmed
            };
            if let Some(trial) = found.filter(unconfirmed) {
                return trial;
            }
            tokio::time::sleep(POLL).await;
        }
    };
    tokio::time::timeout(RECORD, waited)
        .await
        .with_context(|| format!("no trial of {system} within {RECORD:?}"))
}

/// Writes `trial` as the trial `state` records, at the version it is recorded at, and syncs it,
/// so a reboot keeps it.
///
/// # Errors
///
/// The file failing to write.
pub(crate) fn record(state: &Path, trial: &Trial) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(state)?;
    file.write_all(&trial.encoded())?;
    file.as_file().sync_all()?;
    file.persist(state.join(FILE))?;
    fs_err::File::open(state)?.sync_all()?;
    Ok(())
}

/// Removes the trial `state` records.
///
/// # Errors
///
/// The file failing to be removed.
pub(crate) fn remove(state: &Path) -> Result<()> {
    match fs_err::remove_file(state.join(FILE)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A system's toplevel.
    const SYSTEM: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11";

    fn system() -> System {
        nix::test_utils::system(SYSTEM.parse::<StorePath>().expect("a store path"))
    }

    /// Returns `text` as postcard writes a string: its length, then its bytes.
    fn string(text: &str) -> Vec<u8> {
        let length = u8::try_from(text.len()).expect("a string under 128 bytes");
        [&[length][..], text.as_bytes()].concat()
    }

    // Version 3: the system, then the phase by its index, a failure with its error.
    #[test]
    fn trial_is_the_known_answer() {
        let trial = Trial::new(system(), false);
        let phases = [
            (Phase::Unconfirmed, vec![0]),
            (Phase::Confirmed, vec![1]),
            (
                Phase::Failed("exit 1".into()),
                [&[2][..], &string("exit 1")].concat(),
            ),
        ];
        for (phase, known) in phases {
            let trial = trial.with(phase);
            let known = [&[2][..], &string(SYSTEM), &known].concat();
            assert_eq!(trial.encoded(), known);
            assert_eq!(Trial::decode(&known).expect("the vector decodes"), trial);
        }
    }

    // The version before is the failed `Status` a belmont up to 0.56 records: version 2 of a
    // status, its system, its error and its belmont. A trial reads from it as one settled the
    // way that belmont settles it, and is recorded to it for a system that carries that belmont.
    #[test]
    fn trial_of_the_version_before_is_the_known_answer() {
        let recorded = |error: &str| {
            let (error, belmont) = (string(error), string("0.56.0"));
            [&[1][..], &string(SYSTEM), &[1], &error, &belmont].concat()
        };
        let unconfirmed = Trial::decode(&recorded(v2::INCOMPLETE)).expect("the vector decodes");
        assert_eq!(unconfirmed, Trial::new(system(), true));
        let failed = Trial::decode(&recorded("exit 1")).expect("the vector decodes");
        assert_eq!(failed, unconfirmed.with(Phase::Failed("exit 1".into())));

        let status = Status::decode(&unconfirmed.encoded()).expect("a status");
        let expected = Status {
            belmont: protocol::version(),
            ..Status::new(system(), Err(v2::INCOMPLETE.to_owned()))
        };
        assert_eq!(status, expected);
    }

    // The first version of a status, two versions before the trial's, is refused by number.
    #[test]
    fn trial_two_versions_before_is_refused() {
        let bytes = [&[0][..], &string(SYSTEM), &[1], &string("exit 1")].concat();
        let refused = Trial::decode(&bytes).expect_err("a trial two versions old");
        assert!(
            matches!(refused, identity::Error::Version { .. }),
            "{refused}"
        );
    }
}
