//! [`Terminal`]: the terminal the command runs in, with the input a person types.

use std::any::Any;
use std::collections::VecDeque;
use std::io::{self, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use parking_lot::Mutex;
use tokio::io::AsyncWrite;
use zeroize::Zeroizing;

/// The terminal of one run of the command.
///
/// It contains the lines a person types, which are shared by every run of a simulation and each
/// read once by the prompt they respond to; if no line is typed, standard input is not a
/// terminal. It also contains the run's standard input and the bytes written to standard output.
/// Output written to standard error is discarded.
#[derive(Debug, Clone, Default)]
pub(crate) struct Terminal {
    /// The lines typed and not yet read.
    pub(crate) typed: Arc<Mutex<VecDeque<String>>>,
    /// Standard input.
    pub(crate) input: Vec<u8>,
    /// What was written to standard output.
    pub(crate) shown: Arc<Mutex<Vec<u8>>>,
}

impl cli::Terminal for Terminal {
    fn out(&self) -> Box<dyn Write + Send> {
        Box::new(Shown(Arc::clone(&self.shown)))
    }

    fn err(&self) -> Box<dyn Write + Send> {
        Box::new(io::sink())
    }

    fn line(&self, _prompt: &str, _echo: bool) -> io::Result<Option<Zeroizing<String>>> {
        Ok(self.typed.lock().pop_front().map(Zeroizing::new))
    }

    fn input(&self) -> io::Result<Zeroizing<Vec<u8>>> {
        Ok(Zeroizing::new(self.input.clone()))
    }

    fn is_terminal(&self) -> bool {
        !self.typed.lock().is_empty()
    }

    fn attach(&self) -> io::Result<cli::Attached> {
        let input = Bytes::copy_from_slice(&self.input);
        Ok(cli::Attached {
            screen: None,
            sizes: stream::empty().boxed(),
            input: stream::iter([Ok(input)]).boxed(),
            output: Box::pin(Shown(Arc::clone(&self.shown))),
            errors: Box::pin(tokio::io::sink()),
        })
    }

    fn raw(&self) -> io::Result<Box<dyn Any + Send>> {
        Ok(Box::new(()))
    }
}

/// A writer that records a terminal's standard output.
struct Shown(Arc<Mutex<Vec<u8>>>);

impl Write for Shown {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl AsyncWrite for Shown {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(self.get_mut().write(bytes))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
