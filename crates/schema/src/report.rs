//! [`Report`]: an error with its chain of sources, written on one line.

use std::error::Error;
use std::fmt;

/// An error and each of its sources, written on one line and separated by `: `, in the same form
/// as `std::error::Report` and anyhow's `{:#}`. This is the form used in log lines and records.
///
/// # Examples
///
/// ```
/// use std::error::Error;
/// use std::fmt;
/// use std::num::ParseIntError;
///
/// use schema::Report;
///
/// /// The error of reading a port.
/// #[derive(Debug)]
/// struct Unread(ParseIntError);
///
/// impl fmt::Display for Unread {
///     fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
///         f.write_str("failed to read the port")
///     }
/// }
///
/// impl Error for Unread {
///     fn source(&self) -> Option<&(dyn Error + 'static)> {
///         Some(&self.0)
///     }
/// }
///
/// let error = Unread("80a".parse::<u16>().unwrap_err());
/// let written = Report::new(&error).to_string();
/// assert_eq!(written, "failed to read the port: invalid digit found in string");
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
