//! The subprocess edge: nix as `belmont-nix` runs it, and mke2fs as image
//! assembly does. A command is a program, its arguments and the deadline it
//! runs under, with no shell, and what a child writes passes through verbatim,
//! never parsed for control flow. A child is killed when its handle drops and
//! when its deadline fires, so no subprocess outlives its caller and none runs
//! unbounded.
//!
//! A run is read in one of four shapes: [`Command::output`] returns the whole
//! of stdout at the end, [`Command::stream`] delivers both streams line by line
//! as they arrive, [`Command::pipe`] delivers stdout as bytes, and
//! [`Command::run`] reads neither stream and leaves both where this process's
//! own go. Only [`Command::stdin`] writes into a child beyond its arguments.
//!
//! # Examples
//!
//! Running a program to completion, and reading one as it writes:
//!
//! ```
//! use std::time::Duration;
//!
//! use proc::{Command, Item, Stream};
//!
//! const ECHO: Duration = Duration::from_secs(10);
//!
//! # tokio_test_block(async {
//! let out = Command::new("echo", ECHO).arg("hi").output().await?;
//! assert_eq!(out, b"hi\n");
//!
//! let mut run = Command::new("echo", ECHO).arg("hi").stream()?;
//! while let Some(item) = run.next().await {
//!     match item? {
//!         Item::Line { stream, text } => assert_eq!((stream, &*text), (Stream::Stdout, "hi")),
//!         Item::Exit(status) => assert!(status.success()),
//!     }
//! }
//! # Ok::<(), proc::Error>(())
//! # });
//! # fn tokio_test_block<F: std::future::Future<Output = Result<(), proc::Error>>>(f: F) {
//! #     tokio::runtime::Builder::new_current_thread()
//! #         .enable_all()
//! #         .build()
//! #         .unwrap()
//! #         .block_on(f)
//! #         .unwrap();
//! # }
//! ```

use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader, Split};
use tokio::process::{Child, ChildStderr, ChildStdout};
use tokio::time::Instant;

/// The most a single [`Pipe`] read takes from a child.
const CHUNK: usize = 64 << 10;

/// The result of running a program.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A program, its arguments and the deadline it runs under.
///
/// Mirrors `std::process::Command` over the tokio runtime, with no shell: a
/// program runs from the arguments it was given, and from a file only where
/// [`stdin`](Command::stdin) hands it one.
///
/// The deadline is the constructor's, so every verb in this workspace states
/// what its own run may take: a bound the caller chose from what the program
/// does, rather than one a call site remembered to wrap around it.
#[derive(Debug)]
pub struct Command {
    inner: tokio::process::Command,
    deadline: Duration,
}

impl Command {
    /// Returns a command running `program` for at most `deadline`, whose child
    /// is killed if its handle drops or the deadline fires.
    ///
    /// The deadline covers the whole run, spawn to exit, the streaming shapes
    /// included: a consumer reading a [`Run`] or a [`Pipe`] holds the same
    /// bound as one waiting on [`Command::output`].
    #[must_use]
    pub fn new(program: impl AsRef<OsStr>, deadline: Duration) -> Self {
        let mut inner = tokio::process::Command::new(program);
        inner.stdin(Stdio::null()).kill_on_drop(true);
        Self { inner, deadline }
    }

    /// Appends one argument, passed to the child exactly as given.
    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.inner.arg(arg);
        self
    }

    /// Appends several arguments, in order.
    pub fn args(&mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> &mut Self {
        self.inner.args(args);
        self
    }

    /// Sets an environment variable for the child.
    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.inner.env(key, value);
        self
    }

    /// Sets the child's working directory.
    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.inner.current_dir(dir);
        self
    }

    /// Feeds the child `file` on standard input.
    ///
    /// A command reads nothing by default, so a program that takes a document
    /// on stdin is handed the open file rather than its bytes: the child reads
    /// the descriptor directly and nothing is buffered here.
    pub fn stdin(&mut self, file: File) -> &mut Self {
        self.inner.stdin(Stdio::from(file));
        self
    }

    /// Runs to completion, capturing both streams, and returns stdout.
    ///
    /// # Errors
    ///
    /// [`Error::Spawn`] when the program does not start, [`Error::Exit`] when
    /// it exits nonzero (carrying the program's own stderr), [`Error::Deadline`]
    /// when it is still running at its deadline, and [`Error::Io`] when its
    /// output cannot be read.
    pub async fn output(&mut self) -> Result<Vec<u8>> {
        let command = self.describe();
        let child = self
            .inner
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| Error::Spawn {
                command: command.clone(),
                source,
            })?;
        // The child moves into the wait, so a fired deadline drops it and the
        // kill rides that drop.
        let out = match tokio::time::timeout(self.deadline, child.wait_with_output()).await {
            Ok(out) => out.map_err(|source| Error::Io {
                command: command.clone(),
                source,
            })?,
            Err(_) => return Err(self.expired(command)),
        };
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(Error::Exit {
                command,
                status: out.status,
                stderr: out.stderr,
            })
        }
    }

    /// Runs to completion with both streams left where this process's own go,
    /// reading neither.
    ///
    /// What the child writes reaches the caller's own stdout and stderr, which
    /// under a systemd unit is the journal.
    ///
    /// # Errors
    ///
    /// [`Error::Spawn`] when the program does not start, [`Error::Exit`] when
    /// it exits nonzero, carrying no words because the child wrote them out of
    /// this crate's reach, [`Error::Deadline`] when it is still running at its
    /// deadline, and [`Error::Io`] when its status cannot be read.
    pub async fn run(&mut self) -> Result<()> {
        let command = self.describe();
        let mut child = self
            .inner
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|source| Error::Spawn {
                command: command.clone(),
                source,
            })?;
        let status = match tokio::time::timeout(self.deadline, child.wait()).await {
            Ok(status) => status.map_err(|source| Error::Io {
                command: command.clone(),
                source,
            })?,
            Err(_) => return Err(self.expired(command)),
        };
        if status.success() {
            Ok(())
        } else {
            Err(Error::Exit {
                command,
                status,
                stderr: Vec::new(),
            })
        }
    }

    /// Starts the program and reads its output as it arrives.
    ///
    /// # Errors
    ///
    /// [`Error::Spawn`] when the program does not start.
    pub fn stream(&mut self) -> Result<Run> {
        let command = self.describe();
        let mut child = self
            .inner
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| Error::Spawn {
                command: command.clone(),
                source,
            })?;
        let stdout = child
            .stdout
            .take()
            .map(|out| BufReader::new(out).split(b'\n'));
        let stderr = child
            .stderr
            .take()
            .map(|err| BufReader::new(err).split(b'\n'));
        Ok(Run {
            command,
            deadline: self.deadline,
            at: Instant::now() + self.deadline,
            child: Some(child),
            stdout,
            stderr,
        })
    }

    /// Starts the program and reads its standard output as bytes, as they
    /// arrive.
    ///
    /// # Errors
    ///
    /// [`Error::Spawn`] when the program does not start.
    pub fn pipe(&mut self) -> Result<Pipe> {
        let command = self.describe();
        let mut child = self
            .inner
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| Error::Spawn {
                command: command.clone(),
                source,
            })?;
        Ok(Pipe {
            command,
            deadline: self.deadline,
            at: Instant::now() + self.deadline,
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            child: Some(child),
            words: Vec::new(),
        })
    }

    /// Returns the refusal a run still going at its deadline is.
    fn expired(&self, command: String) -> Error {
        Error::Deadline {
            command,
            deadline: self.deadline,
        }
    }

    /// Returns the program and its arguments as one line, for an error to
    /// name.
    ///
    /// Each part is quoted, so an argument holding spaces or a semicolon reads
    /// as one argument.
    fn describe(&self) -> String {
        let cmd = self.inner.as_std();
        std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .map(|part| format!("{:?}", part.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A running child, read item by item.
///
/// Every [`Item::Line`] is delivered before the [`Item::Exit`], which arrives
/// exactly once and last; dropping the run kills the child, and so does its
/// deadline, which then ends the run on [`Error::Deadline`].
#[derive(Debug)]
pub struct Run {
    command: String,
    deadline: Duration,
    /// When the whole run, spawn to exit, is over its bound.
    at: Instant,
    child: Option<Child>,
    stdout: Option<Split<BufReader<ChildStdout>>>,
    stderr: Option<Split<BufReader<ChildStderr>>>,
}

impl Run {
    /// Returns the command line, as an [`Error`] names it: the program and its
    /// arguments, each quoted.
    #[must_use]
    pub fn command(&self) -> &str {
        &self.command
    }

    /// Returns the refusal this run's nonzero `status` is, carrying `stderr`.
    ///
    /// A caller reading [`Item`]s holds the exit status and the words itself,
    /// so this is where it raises the refusal [`Command::output`] raises for
    /// the same exit. `status` is the one this run delivered as
    /// [`Item::Exit`] and `stderr` is what it wrote on [`Stream::Stderr`];
    /// a successful status names an exit that did not refuse.
    #[must_use]
    pub fn exited(&self, status: ExitStatus, stderr: Vec<u8>) -> Error {
        Error::Exit {
            command: self.command.clone(),
            status,
            stderr,
        }
    }

    /// Returns the next item, or `None` once the exit status has been
    /// delivered.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when a stream or the child's status cannot be read, and
    /// [`Error::Deadline`] when the run is still going at its deadline, which
    /// is the last item it delivers.
    pub async fn next(&mut self) -> Option<Result<Item>> {
        let at = self.at;
        match tokio::time::timeout_at(at, self.item()).await {
            Ok(item) => item,
            Err(_) => Some(Err(self.expired())),
        }
    }

    /// Kills the child and returns the deadline refusal, after which the run
    /// delivers nothing.
    fn expired(&mut self) -> Error {
        self.child = None;
        self.stdout = None;
        self.stderr = None;
        Error::Deadline {
            command: self.command.clone(),
            deadline: self.deadline,
        }
    }

    /// Returns the next item, held to nothing but the streams themselves.
    async fn item(&mut self) -> Option<Result<Item>> {
        loop {
            if self.stdout.is_none() && self.stderr.is_none() {
                let mut child = self.child.take()?;
                return Some(
                    child
                        .wait()
                        .await
                        .map(Item::Exit)
                        .map_err(|source| Error::Io {
                            command: self.command.clone(),
                            source,
                        }),
                );
            }
            let (stream, line) = tokio::select! {
                line = next_line(&mut self.stdout) => (Stream::Stdout, line),
                line = next_line(&mut self.stderr) => (Stream::Stderr, line),
            };
            match line {
                Some(Ok(text)) => return Some(Ok(Item::Line { stream, text })),
                Some(Err(source)) => {
                    return Some(Err(Error::Io {
                        command: self.command.clone(),
                        source,
                    }));
                }
                None => (),
            }
        }
    }
}

/// A running child's standard output, read as bytes.
///
/// Every chunk is delivered before the run ends, and a run that exited nonzero
/// ends on [`Error::Exit`], carrying what the child wrote to stderr: a
/// consumer that stops at the first error never reads a truncated run as a
/// whole one. Dropping the pipe kills the child, and so does its deadline,
/// which then ends the pipe on [`Error::Deadline`].
#[derive(Debug)]
pub struct Pipe {
    command: String,
    deadline: Duration,
    /// When the whole run, spawn to exit, is over its bound.
    at: Instant,
    child: Option<Child>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    words: Vec<u8>,
}

impl Pipe {
    /// Returns the command line, as an [`Error`] names it: the program and its
    /// arguments, each quoted.
    #[must_use]
    pub fn command(&self) -> &str {
        &self.command
    }

    /// Returns the next chunk of standard output, or `None` once the child has
    /// exited and every chunk has been delivered.
    ///
    /// # Errors
    ///
    /// [`Error::Exit`] when the child exited nonzero, which is the pipe's last
    /// item, [`Error::Deadline`] when the run is still going at its deadline,
    /// which is likewise its last item, and [`Error::Io`] when a stream or the
    /// child's status cannot be read.
    pub async fn next(&mut self) -> Option<Result<Bytes>> {
        let at = self.at;
        match tokio::time::timeout_at(at, self.chunk()).await {
            Ok(chunk) => chunk,
            Err(_) => Some(Err(self.expired())),
        }
    }

    /// Kills the child and returns the deadline refusal, after which the pipe
    /// delivers nothing.
    fn expired(&mut self) -> Error {
        self.child = None;
        self.stdout = None;
        self.stderr = None;
        Error::Deadline {
            command: self.command.clone(),
            deadline: self.deadline,
        }
    }

    /// Returns the next chunk, held to nothing but the streams themselves.
    async fn chunk(&mut self) -> Option<Result<Bytes>> {
        loop {
            if self.stdout.is_none() && self.stderr.is_none() {
                let mut child = self.child.take()?;
                return match child.wait().await {
                    Ok(status) if status.success() => None,
                    Ok(status) => Some(Err(Error::Exit {
                        command: self.command.clone(),
                        status,
                        stderr: std::mem::take(&mut self.words),
                    })),
                    Err(source) => Some(Err(Error::Io {
                        command: self.command.clone(),
                        source,
                    })),
                };
            }
            // Both streams are drained together, so a child writing more
            // stderr than a pipe buffer holds keeps writing stdout.
            let words = tokio::select! {
                chunk = next_chunk(&mut self.stdout) => match chunk {
                    Some(Ok(bytes)) => return Some(Ok(bytes)),
                    Some(Err(source)) => return Some(Err(Error::Io {
                        command: self.command.clone(),
                        source,
                    })),
                    None => None,
                },
                // A stderr that cannot be read costs the refusal its words
                // and nothing else, so it retires without raising.
                words = next_chunk(&mut self.stderr) => words.and_then(std::result::Result::ok),
            };
            if let Some(words) = words {
                self.words.extend_from_slice(&words);
            }
        }
    }
}

/// Returns the next chunk of a stream, retiring it once it ends or fails to
/// read.
///
/// A retired stream never resolves, so `select!` waits on the other one.
async fn next_chunk<R>(source: &mut Option<R>) -> Option<io::Result<Bytes>>
where
    R: AsyncRead + Unpin,
{
    let Some(reader) = source else {
        return std::future::pending().await;
    };
    let mut chunk = BytesMut::with_capacity(CHUNK);
    match reader.read_buf(&mut chunk).await {
        Ok(0) => {
            *source = None;
            None
        }
        Ok(_) => Some(Ok(chunk.freeze())),
        Err(err) => {
            *source = None;
            Some(Err(err))
        }
    }
}

/// Returns the next line of a stream, decoded lossily and stripped of its
/// terminator, retiring the stream once it ends or fails to read.
///
/// A retired stream never resolves, so `select!` waits on the other one.
///
/// Splitting on the byte rather than reading `String` lines is what makes an
/// `Err` here a genuine I/O failure: a child's bytes are its own and are never
/// required to be UTF-8.
async fn next_line<R>(lines: &mut Option<Split<BufReader<R>>>) -> Option<io::Result<String>>
where
    R: AsyncRead + Unpin,
{
    let Some(reader) = lines else {
        return std::future::pending().await;
    };
    match reader.next_segment().await {
        Ok(Some(mut bytes)) => {
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
            Some(Ok(String::from_utf8_lossy(&bytes).into_owned()))
        }
        Ok(None) => {
            *lines = None;
            None
        }
        Err(err) => {
            *lines = None;
            Some(Err(err))
        }
    }
}

/// What a running child produces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// One line, without its terminator, tagged with the stream it arrived on.
    ///
    /// Bytes that are not UTF-8 decode as replacement characters, so a line
    /// always carries text.
    Line {
        /// The stream the line arrived on.
        stream: Stream,
        /// The line's text, without its terminator.
        text: String,
    },
    /// The status the child exited with.
    Exit(ExitStatus),
}

/// One of a child's two output streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    /// The child's standard output.
    Stdout,
    /// The child's standard error.
    Stderr,
}

impl fmt::Display for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        })
    }
}

/// What a run refuses with: the program did not start, it exited nonzero, it
/// was still running at its deadline, or a read of its output or its status
/// failed. The two streaming shapes raise these after whatever they have
/// already delivered.
///
/// Names the command and the failure, then hands over the program's own
/// words: a foreign tool's stderr is its message to give, not ours to
/// rewrite.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The program did not start.
    #[error("`{command}` did not start")]
    Spawn {
        /// The command line, each part quoted.
        command: String,
        /// What the spawn failed with.
        source: io::Error,
    },
    /// The program ran and exited nonzero, with the stderr it wrote.
    ///
    /// Built by [`Command::output`], [`Run::exited`] and [`Pipe::next`];
    /// `#[non_exhaustive]` keeps the construction inside this crate, so one
    /// exit reads one way wherever it is raised.
    #[error("`{command}` exited with {status}{}", words(stderr))]
    #[non_exhaustive]
    Exit {
        /// The command line, each part quoted.
        command: String,
        /// The status the child exited with.
        status: ExitStatus,
        /// The bytes the child wrote to stderr.
        stderr: Vec<u8>,
    },
    /// The program was still running at its deadline, and was killed.
    ///
    /// The bound is the one [`Command::new`] was given, so what it refuses is
    /// a run that took longer than the verb it belongs to may take.
    #[error("`{command}` was still running after {}s and was killed", deadline.as_secs())]
    Deadline {
        /// The command line, each part quoted.
        command: String,
        /// The bound the run was given.
        deadline: Duration,
    },
    /// The child's output or its status could not be read: an I/O failure,
    /// never a decode.
    #[error("reading from `{command}`")]
    Io {
        /// The command line, each part quoted.
        command: String,
        /// What the read failed with.
        source: io::Error,
    },
}

/// Returns a child's stderr as an [`Error::Exit`] appends it: on its own
/// lines, or nothing at all when the child wrote nothing.
///
/// A foreign tool's stderr is its message to give, not ours to rewrite.
fn words(stderr: &[u8]) -> String {
    match String::from_utf8_lossy(stderr).trim_end() {
        "" => String::new(),
        words => format!("\n{words}"),
    }
}
