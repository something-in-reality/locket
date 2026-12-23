//! [`Proc`]: the host's programs, each run as this process's user, `root` on a host, with the
//! environment that its [`Command`] says and this process's `PATH`.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;

use bytes::Bytes;
use futures::future::{BoxFuture, Fuse, FusedFuture as _};
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _, TryStreamExt as _, stream};
use schema::kernel::Exit;
use schema::nix::{LINES, tail};
use schema::programs::{Command, Size};
use schema::{Error, Transient};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

/// Runs the host's programs.
pub trait Proc: Send + Sync + 'static {
    /// Starts `command`.
    fn spawn(&self, command: Command) -> io::Result<Process>;

    /// Starts `command` on a terminal of its own, `screen`, in a session that the terminal
    /// controls.
    fn show(&self, command: Command, screen: Screen) -> io::Result<Shown>;
}

impl<P: Proc + ?Sized> Proc for Arc<P> {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        (**self).spawn(command)
    }

    fn show(&self, command: Command, screen: Screen) -> io::Result<Shown> {
        (**self).show(command, screen)
    }
}

/// The terminal that a program runs on.
pub struct Screen {
    /// Its size as the program starts.
    pub size: Size,
    /// Each size it takes from then on.
    pub sizes: BoxStream<'static, Size>,
    /// What is typed on it. The terminal stays once this ends.
    pub input: BoxStream<'static, schema::Result<Bytes>>,
}

impl fmt::Debug for Screen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Screen")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// A program started on a terminal.
pub struct Shown {
    /// What is written on the terminal, until the program has ended. Dropping it closes the
    /// terminal, which hangs up what still runs on it.
    pub output: BoxStream<'static, schema::Result<Bytes>>,
    pub status: BoxFuture<'static, io::Result<Exit>>,
}

impl fmt::Debug for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shown").finish_non_exhaustive()
    }
}

/// A started program.
pub struct Process {
    /// Closed when dropped.
    pub stdin: Pin<Box<dyn AsyncWrite + Send>>,
    pub stdout: Pin<Box<dyn AsyncRead + Send>>,
    pub stderr: Pin<Box<dyn AsyncRead + Send>>,
    pub status: BoxFuture<'static, io::Result<Exit>>,
}

impl Process {
    /// Writes `input` to the program and returns its standard output, which ends with the error
    /// that `input` ended with, or that the program failed with, naming the last lines of its
    /// standard error ([`tail`]). A program that stops reading its input ends the writing of it. If
    /// the output is dropped unread, the program is terminated.
    pub fn output(
        self,
        input: BoxStream<'static, schema::Result<Bytes>>,
    ) -> BoxStream<'static, schema::Result<Bytes>> {
        let Process {
            stdin,
            stdout,
            stderr,
            status,
        } = self;
        let beside = async move { tokio::join!(fed(input, stdin), last(stderr)) };
        let reading = Reading {
            stdout: chunks(stdout),
            beside: beside.boxed().fuse(),
            ended: None,
            status,
        };
        let output = stream::unfold(Some(reading), |reading| async move {
            let mut reading = reading?;
            loop {
                tokio::select! {
                    ended = &mut reading.beside, if !reading.beside.is_terminated() => {
                        reading.ended = Some(ended);
                    }
                    chunk = reading.stdout.next() => match chunk {
                        Some(chunk) => return Some((chunk, Some(reading))),
                        None => break,
                    },
                }
            }
            let (fed, output) = match reading.ended.take() {
                Some(ended) => ended,
                None => reading.beside.await,
            };
            let failed = match (fed, reading.status.await) {
                (Fed::Ended(error), _) => error,
                (Fed::Failed(error), _) => Failed::Stdin(error).into(),
                (Fed::Whole, Ok(status)) if status.success() => return None,
                (Fed::Whole, Ok(status)) => Failed::Exited { status, output }.into(),
                (Fed::Whole, Err(error)) => Failed::Status(error).into(),
            };
            Some((Err(failed), None))
        });
        Box::pin(output)
    }
}

struct Reading {
    stdout: BoxStream<'static, schema::Result<Bytes>>,
    /// The writing of standard input and the reading of standard error.
    beside: Fuse<BoxFuture<'static, (Fed, String)>>,
    /// What `beside` returned, once it has.
    ended: Option<(Fed, String)>,
    status: BoxFuture<'static, io::Result<Exit>>,
}

#[derive(Debug)]
pub(crate) enum Fed {
    /// The input ended, or the program stopped reading it.
    Whole,
    Ended(Error),
    Failed(io::Error),
}

pub(crate) async fn fed(
    mut input: BoxStream<'static, schema::Result<Bytes>>,
    mut stdin: Pin<Box<dyn AsyncWrite + Send>>,
) -> Fed {
    while let Some(chunk) = input.next().await {
        let written = match chunk {
            Ok(chunk) => stdin.write_all(&chunk).await,
            Err(error) => return Fed::Ended(error),
        };
        match written {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Fed::Whole,
            Err(error) => return Fed::Failed(error),
        }
    }
    match stdin.shutdown().await {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Fed::Failed(error),
        Ok(()) | Err(_) => Fed::Whole,
    }
}

/// Returns the last lines of `stderr`, with the error that ended it, if one did, as the last.
async fn last(stderr: Pin<Box<dyn AsyncRead + Send>>) -> String {
    let mut lines = BufReader::new(stderr).split(b'\n');
    let mut last = VecDeque::with_capacity(LINES);
    let mut keep = |line: String| {
        if last.len() == LINES {
            last.pop_front();
        }
        last.push_back(line);
    };
    loop {
        match lines.next_segment().await {
            Ok(Some(line)) => keep(String::from_utf8_lossy(&line).into_owned()),
            Ok(None) => break,
            Err(error) => {
                keep(format!("failed to read standard error: {error}"));
                break;
            }
        }
    }
    tail(last.iter().map(String::as_str))
}

#[derive(Debug, thiserror::Error)]
enum Failed {
    #[error(
        "the program {status}{}",
        if output.is_empty() { String::new() } else { format!(": {output}") }
    )]
    Exited {
        status: Exit,
        output: String,
    },
    #[error("failed to write standard input")]
    Stdin(#[source] io::Error),
    #[error("failed to read the exit status")]
    Status(#[source] io::Error),
}

impl Transient for Failed {
    /// A program that exited is not run again.
    fn is_transient(&self) -> bool {
        match self {
            Failed::Exited { .. } => false,
            Failed::Stdin(error) => error.is_transient(),
            Failed::Status(_) => true,
        }
    }
}

pub(crate) fn chunks(
    read: Pin<Box<dyn AsyncRead + Send>>,
) -> BoxStream<'static, schema::Result<Bytes>> {
    let chunks = ReaderStream::new(read).map_err(|error| Error::Retry(error.to_string()));
    Box::pin(chunks)
}

impl fmt::Debug for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Process").finish_non_exhaustive()
    }
}

/// The host's programs, run through `tokio::process`. A program is killed once its status is
/// dropped.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemProc;

impl Proc for SystemProc {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        let mut process = tokio::process::Command::new(&command.program);
        process
            .args(&command.arguments)
            .env_clear()
            .envs(command.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(path) = std::env::var_os("PATH") {
            process.env("PATH", path);
        }
        if let Some(directory) = &command.directory {
            process.current_dir(directory);
        }
        let mut child = process.spawn()?;
        let stdin = child.stdin.take().expect("standard input is piped");
        let stdout = child.stdout.take().expect("standard output is piped");
        let stderr = child.stderr.take().expect("standard error is piped");
        Ok(Process {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Box::pin(stderr),
            status: Box::pin(async move { child.wait().await.and_then(exit) }),
        })
    }

    fn show(&self, command: Command, screen: Screen) -> io::Result<Shown> {
        let (pty, pts) = pty_process::open().map_err(io::Error::other)?;
        pty.resize(sized(screen.size)).map_err(io::Error::other)?;
        let mut process = pty_process::Command::new(&command.program)
            .args(&command.arguments)
            .env_clear()
            .envs(command.environment);
        if let Some(path) = std::env::var_os("PATH") {
            process = process.env("PATH", path);
        }
        if let Some(directory) = &command.directory {
            process = process.current_dir(directory);
        }
        let mut child = process.spawn(pts).map_err(io::Error::other)?;
        let (read, write) = pty.into_split();
        let ended = CancellationToken::new();
        let status = tokio::spawn({
            let ended = ended.clone().drop_guard();
            async move {
                let _ended = ended;
                child.wait().await.and_then(exit)
            }
        });
        Ok(Shown {
            output: shown(read, ended, typed(write, screen)),
            status: Box::pin(async move { status.await.map_err(io::Error::other)? }),
        })
    }
}

fn sized(size: Size) -> pty_process::Size {
    pty_process::Size::new(size.rows, size.columns)
}

async fn typed(mut pty: pty_process::OwnedWritePty, screen: Screen) {
    let (mut sizes, mut input) = (screen.sizes.fuse(), screen.input.fuse());
    loop {
        // A terminal that is closed fails both, and its output has ended.
        tokio::select! {
            Some(size) = sizes.next() => drop(pty.resize(sized(size))),
            Some(Ok(chunk)) = input.next() => drop(pty.write_all(&chunk).await),
            else => return,
        }
    }
}

/// Returns what is written on the terminal `pty`, which is closed once the stream is dropped, and
/// `typing` with it. The stream ends once the program has `ended` and nothing is left to read, as
/// another program that runs on the terminal keeps it open; or once no program does, which Linux
/// says with the error `EIO`.
fn shown(
    pty: pty_process::OwnedReadPty,
    ended: CancellationToken,
    typing: impl Future<Output = ()> + Send + 'static,
) -> BoxStream<'static, schema::Result<Bytes>> {
    let typing = AbortOnDropHandle::new(tokio::spawn(typing));
    let state = (ReaderStream::new(pty), ended, typing);
    let output = stream::unfold(state, |(mut read, ended, typing)| async move {
        let chunk = tokio::select! {
            biased;
            chunk = read.next() => chunk?,
            () = ended.cancelled() => return None,
        };
        let closed = Some(rustix::io::Errno::IO.raw_os_error());
        match chunk {
            Err(error) if error.raw_os_error() == closed => None,
            chunk => Some((
                chunk.map_err(|error| Error::Retry(error.to_string())),
                (read, ended, typing),
            )),
        }
    });
    Box::pin(output)
}

/// Returns the exit status, or the signal that terminated the process.
fn exit(status: std::process::ExitStatus) -> io::Result<Exit> {
    use std::os::unix::process::ExitStatusExt as _;
    let byte = |number: i32| u8::try_from(number).map_err(io::Error::other);
    match (status.code(), status.signal()) {
        (Some(code), _) => byte(code).map(Exit::Exited),
        (None, Some(signal)) => byte(signal).map(Exit::Signaled),
        (None, None) => Err(io::Error::other(format!("no exit status in {status}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(input: BoxStream<'static, schema::Result<Bytes>>) -> Screen {
        Screen {
            size: Size {
                columns: 40,
                rows: 10,
            },
            sizes: stream::pending().boxed(),
            input,
        }
    }

    fn script(script: &str) -> Command {
        Command::new("/bin/sh", ["-c", script])
    }

    #[tokio::test]
    async fn a_program_on_a_screen_has_its_size_what_is_typed_and_its_own_exit() {
        let typed = stream::iter([Ok(Bytes::from_static(b"word\n"))]).chain(stream::pending());
        let mut screen = screen(typed.boxed());
        let (resize, sizes) = futures::channel::mpsc::unbounded();
        screen.sizes = sizes.boxed();
        let told = "stty size; read -r word; echo \"<$word>\"; \
                    until [ \"$(stty size)\" = '20 80' ]; do sleep 0.01; done; exit 7";
        let shown = SystemProc.show(script(told), screen).expect("it starts");
        let mut output = shown.output;
        let mut read = Vec::new();
        while !read.ends_with(b"<word>\r\n") {
            let chunk = output.next().await.expect("more output");
            read.extend_from_slice(&chunk.expect("a chunk"));
        }
        assert!(read.starts_with(b"10 40\r\n") || read.starts_with(b"word\r\n10 40\r\n"));
        let larger = Size {
            columns: 80,
            rows: 20,
        };
        resize.unbounded_send(larger).expect("the terminal is open");
        assert_eq!(output.next().await, None);
        assert_eq!(shown.status.await.ok(), Some(Exit::Exited(7)));
    }

    #[tokio::test]
    async fn dropping_the_output_of_a_program_on_a_screen_hangs_it_up() {
        let waiting = script("echo ready; sleep 60");
        let shown = SystemProc.show(waiting, screen(stream::pending().boxed()));
        let mut shown = shown.expect("it starts");
        let ready = shown.output.next().await.expect("output").expect("a chunk");
        assert_eq!(&ready[..], b"ready\r\n");
        drop(shown.output);
        // SIGHUP.
        assert_eq!(shown.status.await.ok(), Some(Exit::Signaled(1)));
    }

    #[tokio::test]
    async fn an_output_is_whole_and_ends_with_why_its_input_or_its_program_failed() {
        // More than a pipe holds, so it is written while the output is read.
        let bytes = Bytes::from(vec![7; 1 << 20]);
        let cut = Error::Retry("cut".to_owned());
        let failed = Error::Reject("the program exited with status 1: no".to_owned());
        let table = [
            ("cat", vec![Ok(bytes.clone())], bytes.len(), None),
            (
                "cat",
                vec![Ok(bytes.clone()), Err(cut.clone())],
                bytes.len(),
                Some(cut),
            ),
            ("echo no >&2; exit 1", Vec::new(), 0, Some(failed)),
        ];
        for (program, input, length, ended) in table {
            let process = SystemProc.spawn(script(program)).expect("it starts");
            let output: Vec<_> = process.output(stream::iter(input).boxed()).collect().await;
            let read: usize = output.iter().flatten().map(Bytes::len).sum();
            assert_eq!(read, length, "{program}");
            assert_eq!(output.into_iter().find_map(Result::err), ended, "{program}");
        }
    }
}
