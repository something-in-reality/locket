use std::error::Error;
use std::fmt;

/// An error and each of its sources, on one line, separated by `: `.
pub struct Report<E>(E);

impl<E: Error> Report<E> {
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
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
