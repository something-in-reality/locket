//! [`Trial`]: the record of a switch under way, in the state directory, where a reboot keeps it.
//!
//! The switch records the trial before it activates and acts on what it reads there, and the
//! host's process confirms and settles it. Beside the trial, the host's process records why it has
//! not confirmed it: its last reconcile's failure, which the switch's failure then names.

use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use identity::Format;
use nix::System;
use protocol::Status;
use serde::{Deserialize, Serialize};

/// The file in the state directory that holds the trial.
const FILE: &str = "trial";

/// The file in the state directory that holds why the host's process has not confirmed the trial.
const REASON: &str = "unconfirmed";

/// How often a switch reads the trial for its next phase, and converge asks whether the switch
/// still runs.
pub(crate) const POLL: Duration = Duration::from_millis(500);

/// The failure of a trial that stayed unconfirmed: a switch that did not complete.
const INCOMPLETE: &str = "the switch did not complete";

/// The failure of a trial that was confirmed, and whose host then runs another system.
const UNCOMMITTED: &str = "the system was confirmed, and the switch did not commit it";

/// A switch's trial of a system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Trial {
    /// The system the switch tries.
    pub(crate) system: System,
    /// How far the trial has come.
    pub(crate) phase: Phase,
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
}

impl Trial {
    /// Returns the unconfirmed trial of `system`.
    pub(crate) fn new(system: System) -> Self {
        Trial {
            system,
            phase: Phase::Unconfirmed,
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
            Phase::Unconfirmed => INCOMPLETE,
            Phase::Confirmed => UNCOMMITTED,
            Phase::Failed(error) => error,
        };
        Status::new(self.system.clone(), Err(error.to_owned()))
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

/// Writes `trial` as the trial `state` records, whole and synced, so a reboot keeps it.
///
/// # Errors
///
/// The file failing to write.
pub(crate) fn record(state: &Path, trial: &Trial) -> Result<()> {
    identity::file::write(state.join(FILE), 0o600, |file| {
        file.write_all(&trial.encode())
    })?;
    Ok(())
}

/// Removes the trial `state` records, and why the host's process had not confirmed it.
///
/// # Errors
///
/// A file failing to be removed.
pub(crate) fn remove(state: &Path) -> Result<()> {
    match fs_err::remove_file(state.join(FILE)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => remove_reason(state),
    }
}

/// Records `reason` as why the host's process has not confirmed the trial `state` records,
/// whole and synced.
///
/// # Errors
///
/// The file failing to write.
pub(crate) fn record_reason(state: &Path, reason: &str) -> Result<()> {
    identity::file::write(state.join(REASON), 0o600, |file| {
        file.write_all(reason.as_bytes())
    })?;
    Ok(())
}

/// Returns why the host's process has not confirmed the trial `state` records, if it recorded
/// why.
///
/// # Errors
///
/// The file failing to read.
pub(crate) fn reason(state: &Path) -> Result<Option<String>> {
    match fs_err::read(state.join(REASON)) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Removes why the host's process has not confirmed a trial.
///
/// # Errors
///
/// The file failing to be removed.
pub(crate) fn remove_reason(state: &Path) -> Result<()> {
    match fs_err::remove_file(state.join(REASON)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use nix::StorePath;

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

    // Version 1: the system, then the phase by its index, a failure with its error.
    #[test]
    fn trial_is_the_known_answer() {
        let trial = Trial::new(system());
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
            let known = [&[0][..], &string(SYSTEM), &known].concat();
            assert_eq!(trial.encode(), known);
            assert_eq!(Trial::decode(&known).expect("the vector decodes"), trial);
        }
    }

    // A trial of any other version is refused by number.
    #[test]
    fn trial_of_another_version_is_refused() {
        let bytes = [&[1][..], &string(SYSTEM), &[0]].concat();
        let refused = Trial::decode(&bytes).expect_err("a trial of version 2");
        assert!(
            matches!(refused, identity::Error::Version { .. }),
            "{refused}"
        );
    }
}
