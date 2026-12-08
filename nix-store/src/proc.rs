//! Programs of the host through `locket:proc`: `nix-daemon --stdio` as a [`Daemon`], a program
//! run to its exit, and [`futures::io`] over the component model's streams of bytes.
//!
//! This module alone reaches the host. A component's grant `proc` names each program it runs.

use std::fmt;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use futures::io::{AsyncRead, AsyncWrite};
use locket::proc::{Command, StreamReader, StreamResult, StreamWriter};

use crate::daemon::Daemon;
use crate::error::Result;

/// The program that serves the worker protocol on its standard streams.
pub const NIX_DAEMON: &str = "nix-daemon";

/// The most bytes one read of a stream takes.
const CAPACITY: usize = crate::wire::FRAME;

/// Runs `nix-daemon --stdio` and returns a connection over its standard output and input. The
/// daemon exits once the connection is dropped, which closes its input.
///
/// Its standard error is read and passed over, so a message it writes there does not stop it.
///
/// # Errors
///
/// Returns [`Error::Locket`](crate::Error::Locket) where the program does not start, and the
/// errors of [`Daemon::handshake`].
pub async fn daemon() -> Result<Daemon<Reader, Writer>> {
    let (input, stdin) = locket::proc::stdin();
    let child = locket::proc::run(command(NIX_DAEMON, &["--stdio"]), stdin).await?;
    wit_bindgen::spawn_local(drain(child.stderr));
    Daemon::handshake(Reader::new(child.stdout), Writer::new(input)).await
}

/// Reads `stream` to its end, keeping nothing.
async fn drain(mut stream: StreamReader<u8>) {
    loop {
        let (result, _) = stream.read(Vec::with_capacity(CAPACITY)).await;
        if result == StreamResult::Dropped {
            return;
        }
    }
}

/// What a program wrote, and how it exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// Its exit status, which is 128 and the signal's number where a signal ended it.
    pub status: i32,
    /// Its standard output.
    pub stdout: Vec<u8>,
    /// Its standard error.
    pub stderr: Vec<u8>,
}

impl Output {
    /// Returns whether the program exited with status 0.
    pub fn success(&self) -> bool {
        self.status == 0
    }

    /// Returns why the program failed: `what`, its exit status, and the last [`LINES`] lines of
    /// its standard output and error, output first.
    pub fn failure(&self, what: &str) -> String {
        let stdout = String::from_utf8_lossy(&self.stdout);
        let stderr = String::from_utf8_lossy(&self.stderr);
        let lines: Vec<&str> = stdout.lines().chain(stderr.lines()).collect();
        let tail = lines[lines.len().saturating_sub(LINES)..].join("\n");
        format!("{what}: exit status {}\n{tail}", self.status)
    }
}

/// How many of a program's last lines [`Output::failure`] holds.
pub const LINES: usize = 25;

/// Runs `program` with `arguments`, and no input, to its exit.
///
/// # Errors
///
/// Returns the error of [`locket::proc::run`] where the program does not start.
pub async fn output(program: &str, arguments: &[&str]) -> locket::Result<Output> {
    let (input, stdin) = locket::proc::stdin();
    drop(input);
    let child = locket::proc::run(command(program, arguments), stdin).await?;
    let (stdout, stderr) = futures::join!(child.stdout.collect(), child.stderr.collect());
    Ok(Output {
        status: child.status.await,
        stdout,
        stderr,
    })
}

/// Returns the command that runs `program` with `arguments`.
fn command(program: &str, arguments: &[&str]) -> Command {
    Command {
        program: program.to_owned(),
        arguments: arguments
            .iter()
            .map(|&argument| argument.to_owned())
            .collect(),
        environment: Vec::new(),
        directory: None,
    }
}

/// A read of a stream under way: it yields the stream back with what it read.
type Read = Pin<Box<dyn Future<Output = (StreamReader<u8>, StreamResult, Vec<u8>)>>>;

/// A write to a stream under way: it yields the stream back with what it did not write.
type Write = Pin<Box<dyn Future<Output = (StreamWriter<u8>, Vec<u8>)>>>;

/// The readable end of a stream of bytes as an [`AsyncRead`], which ends where the writer drops
/// the stream.
pub struct Reader {
    state: ReadState,
    /// What the last read of the stream yielded.
    buffer: Vec<u8>,
    /// How much of `buffer` has been read.
    position: usize,
}

/// Where a [`Reader`] is.
enum ReadState {
    Idle(StreamReader<u8>),
    Reading(Read),
    Ended,
}

impl Reader {
    /// Returns a reader of `stream`.
    pub fn new(stream: StreamReader<u8>) -> Reader {
        Reader {
            state: ReadState::Idle(stream),
            buffer: Vec::new(),
            position: 0,
        }
    }
}

impl AsyncRead for Reader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        loop {
            if this.position < this.buffer.len() {
                let len = buf.len().min(this.buffer.len() - this.position);
                buf[..len].copy_from_slice(&this.buffer[this.position..this.position + len]);
                this.position += len;
                return Poll::Ready(Ok(len));
            }
            match std::mem::replace(&mut this.state, ReadState::Ended) {
                ReadState::Idle(mut stream) => {
                    this.state = ReadState::Reading(Box::pin(async move {
                        let (result, bytes) = stream.read(Vec::with_capacity(CAPACITY)).await;
                        (stream, result, bytes)
                    }));
                }
                ReadState::Reading(mut read) => match read.as_mut().poll(cx) {
                    Poll::Pending => {
                        this.state = ReadState::Reading(read);
                        return Poll::Pending;
                    }
                    Poll::Ready((stream, result, bytes)) => {
                        this.buffer = bytes;
                        this.position = 0;
                        if result != StreamResult::Dropped {
                            this.state = ReadState::Idle(stream);
                        }
                    }
                },
                ReadState::Ended => return Poll::Ready(Ok(0)),
            }
        }
    }
}

impl fmt::Debug for Reader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reader")
            .field("buffered", &(self.buffer.len() - self.position))
            .finish()
    }
}

/// The writable end of a stream of bytes as an [`AsyncWrite`]: a write is taken at once and
/// completes before the next, a flush, or the close, which drops the stream.
pub struct Writer {
    state: WriteState,
}

/// Where a [`Writer`] is.
enum WriteState {
    Idle(StreamWriter<u8>),
    Writing(Write),
    Closed,
}

impl Writer {
    /// Returns a writer to `stream`.
    pub fn new(stream: StreamWriter<u8>) -> Writer {
        Writer {
            state: WriteState::Idle(stream),
        }
    }

    /// Completes the write under way, if any.
    fn poll_written(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match std::mem::replace(&mut self.state, WriteState::Closed) {
            WriteState::Writing(mut write) => match write.as_mut().poll(cx) {
                Poll::Pending => {
                    self.state = WriteState::Writing(write);
                    Poll::Pending
                }
                Poll::Ready((_, unwritten)) if !unwritten.is_empty() => {
                    Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
                }
                Poll::Ready((stream, _)) => {
                    self.state = WriteState::Idle(stream);
                    Poll::Ready(Ok(()))
                }
            },
            state => {
                self.state = state;
                Poll::Ready(Ok(()))
            }
        }
    }
}

impl AsyncWrite for Writer {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        ready!(this.poll_written(cx))?;
        let WriteState::Idle(mut stream) = std::mem::replace(&mut this.state, WriteState::Closed)
        else {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        };
        let bytes = buf.to_vec();
        this.state = WriteState::Writing(Box::pin(async move {
            let unwritten = stream.write_all(bytes).await;
            (stream, unwritten)
        }));
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().poll_written(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let written = this.poll_written(cx);
        if written.is_ready() {
            this.state = WriteState::Closed;
        }
        written
    }
}

impl fmt::Debug for Writer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match self.state {
            WriteState::Idle(_) => "idle",
            WriteState::Writing(_) => "writing",
            WriteState::Closed => "closed",
        };
        f.debug_struct("Writer").field("state", &state).finish()
    }
}
