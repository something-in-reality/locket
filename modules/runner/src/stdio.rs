//! An app's standard output and error, a line at a time to `tracing`.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use client::identity::Name;
use tokio::io::AsyncWrite;
use wasmtime_wasi::cli::{IsTerminal, StdoutStream};

/// The bytes held without a line feed before they are emitted as a line.
const LINE: usize = 4096;

/// Which of an app's outputs a stream is.
#[derive(Debug, Clone, Copy)]
enum Stream {
    /// Standard output, at `info`.
    Stdout,
    /// Standard error, at `warn`.
    Stderr,
}

/// An app's standard output or error: each line an event with field `app`.
#[derive(Debug, Clone)]
pub(crate) struct Output {
    app: Name,
    stream: Stream,
}

impl Output {
    /// Returns app `app`'s standard output.
    pub(crate) fn stdout(app: Name) -> Output {
        Output {
            app,
            stream: Stream::Stdout,
        }
    }

    /// Returns app `app`'s standard error.
    pub(crate) fn stderr(app: Name) -> Output {
        Output {
            app,
            stream: Stream::Stderr,
        }
    }

    /// Emits `line`, without its line feed.
    fn emit(&self, line: &[u8]) {
        let line = String::from_utf8_lossy(line.strip_suffix(b"\n").unwrap_or(line));
        match self.stream {
            Stream::Stdout => tracing::info!(app = %self.app, "{line}"),
            Stream::Stderr => tracing::warn!(app = %self.app, "{line}"),
        }
    }
}

impl IsTerminal for Output {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdoutStream for Output {
    fn async_stream(&self) -> Box<dyn AsyncWrite + Send + Sync> {
        Box::new(Lines {
            output: self.clone(),
            line: Vec::new(),
        })
    }
}

/// A writer that emits each complete line, and the rest when shut down or dropped.
#[derive(Debug)]
struct Lines {
    output: Output,
    line: Vec<u8>,
}

impl Lines {
    /// Emits the line held, if any.
    fn emit(&mut self) {
        if !self.line.is_empty() {
            self.output.emit(&self.line);
            self.line.clear();
        }
    }
}

impl AsyncWrite for Lines {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        for piece in bytes.split_inclusive(|&byte| byte == b'\n') {
            this.line.extend_from_slice(piece);
            if piece.ends_with(b"\n") || this.line.len() >= LINE {
                this.emit();
            }
        }
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().emit();
        Poll::Ready(Ok(()))
    }
}

impl Drop for Lines {
    fn drop(&mut self) {
        self.emit();
    }
}
