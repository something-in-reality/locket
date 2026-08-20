//! The subprocess edge: nix, as `build` realises with it and as `lock`
//! fetches with it. A command is a program and its arguments — there is no
//! shell — and what a child writes passes through verbatim, never parsed for
//! control flow. A child is killed when its handle drops, so no subprocess
//! outlives its caller. `services/object/src/ingest.rs` and
//! `belmont-nixos/src/switch.rs` run their own `std::process::Command`: each
//! wants stdio this crate does not offer — an inherited stderr, and a file on
//! stdin.

use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader, Split};
use tokio::process::{Child, ChildStderr, ChildStdout};

/// The result of running a program.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A program and its arguments. Mirrors `std::process::Command` over the
/// tokio runtime, with the arguments as the only channel to the child: no
/// shell, and no stdin — a program runs from what it was given.
#[derive(Debug)]
pub struct Command(tokio::process::Command);

impl Command {
    /// A command running `program`, whose child is killed if its handle
    /// drops.
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        let mut inner = tokio::process::Command::new(program);
        inner.stdin(Stdio::null()).kill_on_drop(true);
        Self(inner)
    }

    /// Append one argument, passed to the child exactly as given.
    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.0.arg(arg);
        self
    }

    /// Append several arguments, in order.
    pub fn args(&mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> &mut Self {
        self.0.args(args);
        self
    }

    /// Set an environment variable for the child.
    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.0.env(key, value);
        self
    }

    /// Set the child's working directory.
    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.0.current_dir(dir);
        self
    }

    /// Run to completion, capturing both streams, and return stdout. A
    /// nonzero exit is [`Error::Exit`], carrying the program's own stderr.
    pub async fn output(&mut self) -> Result<Vec<u8>> {
        let command = self.describe();
        let child = self
            .0
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| Error::Spawn {
                command: command.clone(),
                source,
            })?;
        let out = child.wait_with_output().await.map_err(|source| Error::Io {
            command: command.clone(),
            source,
        })?;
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

    /// [`output`](Command::output) from a caller that is not asynchronous,
    /// bounded by `within`: past the deadline the child is killed and the run
    /// is [`Error::Timeout`].
    ///
    /// The run is driven by a runtime of its own on a thread of its own, so a
    /// caller already inside a runtime — under `block_in_place`, say — blocks
    /// here safely.
    pub fn output_blocking(&mut self, within: Duration) -> Result<Vec<u8>> {
        let command = self.describe();
        std::thread::scope(|scope| {
            let run = scope.spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|source| Error::Io {
                        command: command.clone(),
                        source,
                    })?;
                // The timeout drops the run, which drops the child, which
                // kills it: the deadline is what the bound is made of. The
                // bound is built inside `block_on`, where the timer it reads
                // is running.
                runtime
                    .block_on(async { tokio::time::timeout(within, self.output()).await })
                    .map_err(|_| Error::Timeout {
                        command: command.clone(),
                        within,
                    })?
            });
            run.join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }

    /// Start the program and read its output as it arrives.
    pub fn stream(&mut self) -> Result<Run> {
        let command = self.describe();
        let mut child = self
            .0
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
            child: Some(child),
            stdout,
            stderr,
        })
    }

    /// The program and its arguments as one line, for an error to name. Each
    /// part is quoted, so an argument holding spaces or a semicolon reads as
    /// one argument.
    fn describe(&self) -> String {
        let cmd = self.0.as_std();
        std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .map(|part| format!("{:?}", part.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A running child, read item by item. Every [`Item::Line`] is delivered
/// before the [`Item::Exit`], which arrives exactly once and last; dropping
/// the run kills the child.
#[derive(Debug)]
pub struct Run {
    command: String,
    child: Option<Child>,
    stdout: Option<Split<BufReader<ChildStdout>>>,
    stderr: Option<Split<BufReader<ChildStderr>>>,
}

impl Run {
    /// The command line, as an [`Error`] names it: the program and its
    /// arguments, each quoted.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// The next item, or `None` once the exit status has been delivered.
    pub async fn next(&mut self) -> Option<Result<Item>> {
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
                None => continue,
            }
        }
    }
}

/// The next line of a stream, decoded lossily and stripped of its terminator,
/// retiring the stream once it ends or fails to read. A retired stream never
/// resolves, so `select!` waits on the other one.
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
    /// One line, without its terminator, tagged with the stream it arrived
    /// on. Bytes that are not UTF-8 decode as replacement characters, so a
    /// line always carries text.
    Line { stream: Stream, text: String },
    /// The status the child exited with.
    Exit(ExitStatus),
}

/// One of a child's two output streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    Stdout,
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

/// A run that produced no output: the program did not start, exited nonzero,
/// or could not be read.
#[derive(Debug)]
pub enum Error {
    /// The program did not start.
    Spawn { command: String, source: io::Error },
    /// The program ran and exited nonzero, with the stderr it wrote.
    Exit {
        command: String,
        status: ExitStatus,
        stderr: Vec<u8>,
    },
    /// The child's output or its status could not be read — an I/O failure,
    /// never a decode.
    Io { command: String, source: io::Error },
    /// The program ran past a blocking caller's deadline and was killed.
    Timeout { command: String, within: Duration },
}

impl fmt::Display for Error {
    /// Names the command and the failure, then hands over the program's own
    /// words: a foreign tool's stderr is its message to give, not ours to
    /// rewrite.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { command, source } => write!(f, "`{command}` did not start: {source}"),
            Self::Exit {
                command,
                status,
                stderr,
            } => {
                write!(f, "`{command}` exited with {status}")?;
                match String::from_utf8_lossy(stderr).trim_end() {
                    "" => Ok(()),
                    words => write!(f, "\n{words}"),
                }
            }
            Self::Io { command, source } => write!(f, "reading from `{command}`: {source}"),
            Self::Timeout { command, within } => {
                write!(
                    f,
                    "`{command}` did not finish within {within:?} and was killed"
                )
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source, .. } | Self::Io { source, .. } => Some(source),
            Self::Exit { .. } | Self::Timeout { .. } => None,
        }
    }
}
