//! [`Terminal`]: the terminal the command runs at, as a person at it types.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use zeroize::Zeroizing;

use crate::internet::lock;

/// The terminal of one run of the command: the lines a person types, shared by each run of a
/// simulation, each read once by the question it answers, and where none is typed, standard
/// input that is no terminal; the run's standard input; and what it shows on standard output.
/// What it writes to standard error is discarded.
#[derive(Debug, Clone, Default)]
pub(crate) struct Terminal {
    /// The lines typed and not yet read.
    pub(crate) typed: Arc<Mutex<VecDeque<String>>>,
    /// Standard input.
    pub(crate) input: Vec<u8>,
    /// What was written to standard output.
    pub(crate) shown: Arc<Mutex<Vec<u8>>>,
}

impl locket_cli::Terminal for Terminal {
    fn out(&self) -> Box<dyn Write + Send> {
        Box::new(Shown(Arc::clone(&self.shown)))
    }

    fn err(&self) -> Box<dyn Write + Send> {
        Box::new(io::sink())
    }

    fn line(&self, _prompt: &str, _echo: bool) -> io::Result<Option<Zeroizing<String>>> {
        Ok(lock(&self.typed).pop_front().map(Zeroizing::new))
    }

    fn input(&self) -> io::Result<Zeroizing<Vec<u8>>> {
        Ok(Zeroizing::new(self.input.clone()))
    }

    fn is_terminal(&self) -> bool {
        !lock(&self.typed).is_empty()
    }
}

/// A writer of what a terminal shows on standard output.
struct Shown(Arc<Mutex<Vec<u8>>>);

impl Write for Shown {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        lock(&self.0).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
