//! The directories a component's grant `filesystem` names, and the failures of
//! `wasi:filesystem` as [`Error`]s.

use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{Descriptor, ErrorCode};

use schema::{Error, Result};

/// Returns the directory at `path` the component is granted.
///
/// # Errors
///
/// Returns [`Error::Reject`] where no directory is granted at `path`.
pub fn directory(path: &str) -> Result<Descriptor> {
    preopens::get_directories()
        .into_iter()
        .find_map(|(directory, granted)| (granted == path).then_some(directory))
        .ok_or_else(|| Error::Reject(format!("`{path}` is not granted")))
}

/// Returns the error of `action`, a filesystem operation that failed with `code`:
/// [`Error::Retry`] where the failure may pass (the device is busy, full or failing, or the call
/// was interrupted), and [`Error::Reject`] otherwise, the grant's refusal among them.
pub fn failed(action: &str, code: ErrorCode) -> Error {
    let message = format!("{action}: {code}");
    match code {
        ErrorCode::Busy
        | ErrorCode::Deadlock
        | ErrorCode::InProgress
        | ErrorCode::Interrupted
        | ErrorCode::Io
        | ErrorCode::InsufficientMemory
        | ErrorCode::InsufficientSpace
        | ErrorCode::Quota
        | ErrorCode::TextFileBusy => Error::Retry(message),
        _ => Error::Reject(message),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn a_refusal_of_the_grant_is_rejected_and_a_failing_device_retried() {
        for refused in [
            ErrorCode::Access,
            ErrorCode::NotPermitted,
            ErrorCode::ReadOnly,
        ] {
            assert_matches!(failed("read `a`", refused), Error::Reject(_));
        }
        for passing in [ErrorCode::Io, ErrorCode::Busy, ErrorCode::InsufficientSpace] {
            assert_matches!(failed("read `a`", passing), Error::Retry(_));
        }
    }
}
