//! [`Report`]: an error with its chain of sources, written on one line.

use std::error::Error;
use std::fmt;

/// An error and each of its sources, written on one line, each joined to the next by `: `, as
/// `std::error::Report` writes them and anyhow's `{:#}` does: the form a log line or a record takes.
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
    /// Writes what [`Display`](fmt::Display) writes, so `{:?}` shows the chain too.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
