//! [`Report`]: an error with its chain of sources, written on one line.

use std::error::Error;
use std::fmt;

/// An error and each of its sources, written on one line and separated by `: `, in the same form
/// as `std::error::Report` and anyhow's `{:#}`. This is the form used in log lines and records.
///
/// # Examples
///
/// ```
/// use schema::Report;
///
/// let error = schema::decode::<u8>(&[]).unwrap_err();
/// assert!(Report::new(&error).to_string().starts_with("undecodable: "));
/// ```
pub struct Report<E>(E);

impl<E: Error> Report<E> {
    /// Returns the report of `error`.
    pub fn new(error: E) -> Self {
        Report(error)
    }
}

impl<E: Error> From<E> for Report<E> {
    fn from(error: E) -> Self {
        Report(error)
    }
}

impl<E: Error> fmt::Display for Report<E> {
    /// Writes the error, then `: ` and each source in turn.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)?;
        let mut source = self.0.source();
        while let Some(cause) = source {
            write!(f, ": {cause}")?;
            source = cause.source();
        }
        Ok(())
    }
}

impl<E: Error> fmt::Debug for Report<E> {
    /// Writes the same output as [`Display`](fmt::Display), so `{:?}` also shows the chain.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
