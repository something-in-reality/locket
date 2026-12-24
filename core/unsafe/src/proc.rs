//! [`Proc`]: the host's programs, each run as this process's user, `root` on a host, with the
//! environment that its [`Command`] says and this process's `PATH`.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::pin::{Pin, pin};
use std::process::Stdio;
use std::sync::Arc;

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use schema::kernel::Exit;
use schema::nix::{LINES, tail};
use schema::programs::{Command, Input, Size};
use schema::{Error, Transient};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::oneshot;
use tokio_util::io::{ReaderStream, StreamReader};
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
    /// What is typed on it, and each size it takes from then on. The terminal stays once this ends.
    pub input: BoxStream<'static, schema::Result<Input>>,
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

/// A program's standard input, closed when dropped.
type Stdin = Pin<Box<dyn AsyncWrite + Send>>;

/// A started program.
pub struct Process {
    /// Its process's id.
    pub id: u32,
    pub stdin: Stdin,
    pub stdout: Pin<Box<dyn AsyncRead + Send>>,
    pub stderr: Pin<Box<dyn AsyncRead + Send>>,
    pub status: BoxFuture<'static, io::Result<Exit>>,
}

/// A program that is given its input.
pub(crate) struct Running {
    pub(crate) stdout: BoxStream<'static, schema::Result<Bytes>>,
    pub(crate) stderr: BoxStream<'static, schema::Result<Bytes>>,
    /// How the program ended, or why its input was cut short, which ends it. Dropping this ends it
    /// too.
    pub(crate) ended: BoxFuture<'static, schema::Result<Exit>>,
}

impl Process {
    /// Writes `input` to the program, which may stop reading it.
    ///
    /// The program is ended if `input` is cut short, or if what this returns is dropped. Its input
    /// stays open until `hang_up` is done, so only a program that outlives that reads an end.
    pub(crate) fn run(
        self,
        input: BoxStream<'static, schema::Result<Bytes>>,
        hang_up: impl Future<Output = ()> + Send + 'static,
    ) -> Running {
        let (told, ended) = oneshot::channel();
        tokio::spawn(run(self.stdin, input, self.status, hang_up, told));
        Running {
            stdout: chunks(self.stdout),
            stderr: chunks(self.stderr),
            ended: Box::pin(async move {
                ended
                    .await
                    .map_err(|error| Failed::Status(io::Error::other(error)))?
            }),
        }
    }

    /// Writes `input` to the program and returns its standard output, which ends with the error
    /// that `input` was cut short with, or that the program failed with, naming the last lines of
    /// its standard error ([`tail`]). If the output is dropped unread, the program is terminated.
    pub fn output(
        self,
        input: BoxStream<'static, schema::Result<Bytes>>,
    ) -> BoxStream<'static, schema::Result<Bytes>> {
        let Running {
            stdout,
            stderr,
            ended,
        } = self.run(input, std::future::ready(()));
        let stderr = AbortOnDropHandle::new(tokio::spawn(last(stderr)));
        let failed = async move {
            let status = match ended.await {
                Ok(status) if status.success() => return None,
                Ok(status) => status,
                Err(error) => return Some(Err(error)),
            };
            let output = stderr.await.unwrap_or_else(|error| error.to_string());
            Some(Err(Failed::Exited { status, output }.into()))
        };
        let failed = stream::once(failed).filter_map(std::future::ready);
        stdout.chain(failed).boxed()
    }
}

/// Tells `told` how the program ended, or that its input was cut short.
async fn run(
    stdin: Stdin,
    input: BoxStream<'static, schema::Result<Bytes>>,
    mut status: BoxFuture<'static, io::Result<Exit>>,
    hang_up: impl Future<Output = ()>,
    mut told: oneshot::Sender<schema::Result<Exit>>,
) {
    let mut feeding = pin!(fed(input, stdin));
    let cut = async {
        match feeding.as_mut().await {
            Ok(()) => std::future::pending().await,
            Err(cut) => cut,
        }
    };
    let cut = tokio::select! {
        biased;
        ended = &mut status => {
            drop(told.send(ended.map_err(|error| Failed::Status(error).into())));
            return;
        }
        cut = cut => Some(cut),
        () = told.closed() => None,
    };
    // The program would take what it has read for whole if its input ended before it is hung up.
    tokio::select! {
        _ = &mut status => {}
        () = hang_up => {}
    }
    drop(status);
    if let Some((error, _stdin)) = cut {
        drop(told.send(Err(error)));
    }
}

/// Writes `input` to `stdin` until it ends or the program stops reading it. Returns `stdin`, still
/// open, and why where `input` is cut short.
async fn fed(
    mut input: BoxStream<'static, schema::Result<Bytes>>,
    mut stdin: Stdin,
) -> Result<(), (Error, Stdin)> {
    while let Some(chunk) = input.next().await {
        let written = match chunk {
            Ok(chunk) => stdin.write_all(&chunk).await,
            Err(error) => return Err((Failed::Cut(error).into(), stdin)),
        };
        match written {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
            Err(error) => return Err((Failed::Stdin(error).into(), stdin)),
        }
    }
    // The program may have stopped reading, and it reads the end once this is closed.
    drop(stdin.shutdown().await);
    Ok(())
}

/// Returns the last lines of `stderr`, with the error that ended it, if one did, as the last.
async fn last(stderr: BoxStream<'static, schema::Result<Bytes>>) -> String {
    let read = StreamReader::new(stderr.map_err(io::Error::other));
    let mut lines = read.split(b'\n');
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
    Exited { status: Exit, output: String },
    #[error("the input was cut short")]
    Cut(#[source] Error),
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
            Failed::Cut(error) => error.is_transient(),
            Failed::Stdin(error) => error.is_transient(),
            Failed::Status(_) => true,
        }
    }
}

fn chunks(read: Pin<Box<dyn AsyncRead + Send>>) -> BoxStream<'static, schema::Result<Bytes>> {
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
        let id = child.id().expect("the program has not been waited for");
        let stdin = child.stdin.take().expect("standard input is piped");
        let stdout = child.stdout.take().expect("standard output is piped");
        let stderr = child.stderr.take().expect("standard error is piped");
        Ok(Process {
            id,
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
            output: shown(read, ended, typed(write, screen.input)),
            status: Box::pin(async move { status.await.map_err(io::Error::other)? }),
        })
    }
}

fn sized(size: Size) -> pty_process::Size {
    pty_process::Size::new(size.rows, size.columns)
}

async fn typed(
    mut pty: pty_process::OwnedWritePty,
    mut input: BoxStream<'static, schema::Result<Input>>,
) {
    while let Some(Ok(input)) = input.next().await {
        // A terminal that is closed fails either, and its output has ended.
        match input {
            Input::Bytes(bytes) => drop(pty.write_all(&bytes).await),
            Input::Resize(size) => drop(pty.resize(sized(size))),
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
    use std::time::Duration;

    use super::*;

    fn screen(input: BoxStream<'static, schema::Result<Input>>) -> Screen {
        Screen {
            size: Size {
                columns: 40,
                rows: 10,
            },
            input,
        }
    }

    fn script(script: &str) -> Command {
        Command::new("/bin/sh", ["-c", script])
    }

    #[tokio::test]
    async fn a_program_on_a_screen_has_its_size_what_is_typed_and_its_own_exit() {
        let (does, input) = futures::channel::mpsc::unbounded();
        let does = |input| {
            does.unbounded_send(Ok(input))
                .expect("the terminal is open")
        };
        does(Input::Bytes(b"word\n".to_vec()));
        let screen = screen(input.boxed());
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
        does(Input::Resize(larger));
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
    async fn an_output_is_whole_and_ends_with_why_its_program_failed() {
        // More than a pipe holds, so it is written while the output is read.
        let bytes = Bytes::from(vec![7; 1 << 20]);
        let failed = Error::Reject("the program exited with status 1: no".to_owned());
        let table = [
            ("cat", vec![Ok(bytes.clone())], bytes.len(), None),
            ("cat >&2; echo done", vec![Ok(bytes.clone())], 5, None),
            ("cat; echo done", Vec::new(), 5, None),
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

    #[tokio::test]
    async fn a_program_ends_once_it_exits_though_what_it_left_running_reads_its_input() {
        let leaves = script("exec 3<&0; cat <&3 & echo left");
        let process = SystemProc.spawn(leaves).expect("it starts");
        let (_input, read) = futures::channel::mpsc::unbounded();
        // The `cat` holds both outputs open until its input ends.
        let output: Vec<_> = process.output(read.boxed()).collect().await;
        assert_eq!(output, [Ok("left\n".into())]);
    }

    #[tokio::test]
    async fn a_program_whose_input_is_cut_short_is_ended_before_it_reads_an_end() {
        let cut = Error::Retry("lost".to_owned());
        let directory = tempfile::tempdir().expect("a directory");
        let [began, whole] = ["began", "whole"].map(|name| directory.path().join(name));
        let [begins, ends] = [&began, &whole].map(|path| path.display().to_string());
        let program = format!("read -r line; echo > {begins}; cat; echo > {ends}");
        for lost in [true, false] {
            let process = SystemProc.spawn(script(&program)).expect("it starts");
            let (input, read) = futures::channel::mpsc::unbounded();
            let mut output = process.output(read.boxed());
            input
                .unbounded_send(Ok("half\nof".into()))
                .expect("it reads");
            while !began.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if lost {
                input.unbounded_send(Err(cut.clone())).expect("it reads");
                let last = output
                    .by_ref()
                    .filter_map(|chunk| std::future::ready(chunk.err()));
                let last: Vec<_> = last.collect().await;
                let said = Error::Retry("the input was cut short: lost".to_owned());
                assert_eq!(last, [said]);
            }
            drop(output);
            // Where nobody reads the output, the input is let go once the program has ended.
            while !input.is_closed() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!whole.exists(), "{lost}");
            std::fs::remove_file(&began).expect("it began");
        }
    }
}
