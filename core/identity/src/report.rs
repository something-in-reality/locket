//! [`Report`]: an error with its chain of sources, written on one line.

use std::error::Error;
use std::fmt;

/// An error and each of its sources, written on one line, each joined to the next by `: `, as
/// `std::error::Report` writes them and anyhow's `{:#}` does: the form a log line or a record takes.
///
/// # Examples
///
/// ```
/// use identity::Report;
///
/// let error = identity::Credential::<identity::Host>::try_from(&[0xff][..]).unwrap_err();
/// let line = Report::new(&error).to_string();
/// assert!(line.starts_with("failed to decode a credential: "));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// An error of `message` caused by `source`, if any.
    #[derive(Debug)]
    struct Failed {
        message: &'static str,
        source: Option<Box<Failed>>,
    }

    impl fmt::Display for Failed {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.message)
        }
    }

    impl Error for Failed {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            self.source
                .as_deref()
                .map(|source| source as &(dyn Error + 'static))
        }
    }

    fn failed(messages: &[&'static str]) -> Failed {
        let (message, rest) = messages.split_first().expect("a message");
        Failed {
            message,
            source: (!rest.is_empty()).then(|| Box::new(failed(rest))),
        }
    }

    // Each source follows its error after `: `, in order, and an error without a source is its
    // message alone.
    #[test]
    fn report_joins_the_chain_on_one_line() {
        let error = failed(&["failed to read `a`", "invalid credential", "end of buffer"]);
        assert_eq!(
            Report::new(&error).to_string(),
            "failed to read `a`: invalid credential: end of buffer"
        );
        assert_eq!(
            format!("{:?}", Report::new(&error)),
            Report::new(&error).to_string()
        );
        assert_eq!(Report::new(failed(&["alone"])).to_string(), "alone");
    }

    // A crate's error reports its source: postcard's refusal follows the decoding's message.
    #[test]
    fn report_of_a_decoding_names_postcards_refusal() {
        let error = crate::Credential::<crate::Host>::try_from(&[][..])
            .expect_err("no credential is empty");
        let report = Report::new(&error).to_string();
        let source = error.source().expect("a decoding has a source").to_string();
        assert_eq!(report, format!("{error}: {source}"));
    }
}
