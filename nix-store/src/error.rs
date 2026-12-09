//! [`Error`], why running a program, or reading what nix wrote, failed.

/// Why running a program, or reading what nix wrote, failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A request of locket failed: a program did not start, or the log or a container did not
    /// answer.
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
    /// A narinfo lacks a field it needs.
    #[error("narinfo lacks `{0}`")]
    Missing(&'static str),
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
    /// sent again ([`locket::schema::Error::Retry`]).
    pub fn is_transient(&self) -> bool {
        matches!(self, Error::Locket(locket::schema::Error::Retry(_)))
    }

    /// Returns what the failure reports to a person: the lines a program wrote last, where it
    /// wrote any, or else the error followed by each of its sources.
    pub fn reason(&self) -> String {
        match self {
            Error::Exited { cause, .. } if !cause.is_empty() => cause.clone(),
            error => locket::schema::Report::new(error).to_string(),
        }
    }
}

/// The result of running a program, or reading what nix wrote.
pub type Result<T, E = Error> = std::result::Result<T, E>;
