//! [`Error`], why running a program, or reading what nix wrote, failed.

/// Why running a program, or reading what nix wrote, failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A request of locket failed: a program did not start, or the log, a container or another
    /// host's store did not answer, or refused.
    #[error(transparent)]
    Locket(#[from] locket::schema::Error),
    /// A program exited with a status other than 0.
    #[error("`{program}` exited with status {status}")]
    Exited {
        /// The program.
        program: String,
        /// Its exit status: 128 and the signal's number where a signal ended it.
        status: i32,
        /// What it reported last, one per line: nix's error messages and any other line of its
        /// standard error.
        cause: String,
    },
    /// The host's store did not take what it fetches: a substitution or an import failed. A
    /// fetch changes nothing the host runs, so it is taken again.
    #[error("not fetched")]
    Unfetched(#[source] Box<Error>),
    /// A value nix wrote, or a setting that names one, does not parse.
    #[error("invalid {what}: `{value}`")]
    Invalid {
        /// What the value is.
        what: &'static str,
        /// The value.
        value: String,
    },
}

impl Error {
    /// Returns whether what failed may succeed if done again: a request of locket that may be
    /// sent again ([`locket::schema::Error::Retry`]), and a fetch ([`Error::Unfetched`]).
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Error::Locket(locket::schema::Error::Retry(_)) | Error::Unfetched(_)
        )
    }

    /// Returns what the failure reports to a person: the lines a program wrote last, where it
    /// wrote any, or else the error followed by each of its sources.
    pub fn reason(&self) -> String {
        match self {
            Error::Exited { cause, .. } if !cause.is_empty() => cause.clone(),
            Error::Unfetched(source) => source.reason(),
            error => locket::schema::Report::new(error).to_string(),
        }
    }
}

impl From<Error> for locket::schema::Error {
    /// Returns `error` as a request answers it: [`Retry`](locket::schema::Error::Retry) where it
    /// is transient, and [`Reject`](locket::schema::Error::Reject) otherwise.
    fn from(error: Error) -> locket::schema::Error {
        match error {
            Error::Locket(error) => error,
            error if error.is_transient() => locket::schema::Error::Retry(error.reason()),
            error => locket::schema::Error::Reject(error.reason()),
        }
    }
}

/// The result of running a program, or reading what nix wrote.
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    // A fetch that failed is taken again, whatever failed; a program's failure alone is not.
    #[test]
    fn a_failed_fetch_is_transient_whatever_failed() {
        let exited = || Error::Exited {
            program: "nix-store".into(),
            status: 1,
            cause: "unable to download: HTTP error 503".into(),
        };
        assert!(!exited().is_transient());
        assert!(Error::Unfetched(Box::new(exited())).is_transient());
        let rejected = Error::Locket(locket::schema::Error::Reject("failed".into()));
        assert!(!rejected.is_transient());
    }
}
