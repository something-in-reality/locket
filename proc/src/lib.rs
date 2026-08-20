//! The subprocess edge: every program the workspace runs starts here. A
//! command is a program and its arguments — there is no shell — and what a
//! child writes passes through verbatim, never parsed for control flow. A
//! child is killed when its handle drops, so no subprocess outlives its
//! caller.

use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader, Lines};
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
        let stdout = child.stdout.take().map(|out| BufReader::new(out).lines());
        let stderr = child.stderr.take().map(|err| BufReader::new(err).lines());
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
    stdout: Option<Lines<BufReader<ChildStdout>>>,
    stderr: Option<Lines<BufReader<ChildStderr>>>,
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

/// The next line of a stream, retiring the stream once it ends or fails to
/// read. A line that is not UTF-8 costs that line; the stream reads on. A
/// retired stream never resolves, so `select!` waits on the other one.
async fn next_line<R>(lines: &mut Option<Lines<BufReader<R>>>) -> Option<io::Result<String>>
where
    R: AsyncRead + Unpin,
{
    let Some(reader) = lines else {
        return std::future::pending().await;
    };
    match reader.next_line().await {
        Ok(Some(text)) => Some(Ok(text)),
        Ok(None) => {
            *lines = None;
            None
        }
        // A line that is not UTF-8 costs that line; the stream reads on.
        Err(err) if err.kind() == io::ErrorKind::InvalidData => Some(Err(err)),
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
    /// on.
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
    /// The child's output or its status could not be read.
    Io { command: String, source: io::Error },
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
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source, .. } | Self::Io { source, .. } => Some(source),
            Self::Exit { .. } => None,
        }
    }
}
