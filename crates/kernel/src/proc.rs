//! [`Proc`]: the host's programs, and `locket:kernel/programs`, through which a component runs
//! those it is connected for.
//!
//! A program runs with the environment specified by the command and the kernel's `PATH`. Its
//! standard input is read from the component's stream, and its standard output, standard error
//! and exit status are returned as two streams and a future. Native code reads a program's
//! standard output as one stream that ends with how the program ended ([`Process::output`]), and
//! runs one on a terminal of its own ([`Proc::show`]).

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
use schema::interface::kernel::PROGRAMS;
use schema::kernel::Exit;
use schema::login::Size;
use schema::nix::{LINES, tail};
use schema::{Error, Transient, native};
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use wasmtime::AsContextMut;
use wasmtime::component::{Accessor, FutureReader, HasData, Linker, StreamReader};

use crate::pipe::WriteConsumer;
use crate::state::State;
use crate::{bindings, pipe};

/// A program to run, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// The program, found on the host's path.
    pub program: String,
    /// Its arguments, after its name.
    pub arguments: Vec<String>,
    /// Its environment, each a variable's name and value.
    pub environment: Vec<(String, String)>,
    /// The directory it runs in, or `None` for the kernel's own.
    pub directory: Option<String>,
}

/// Runs the host's programs.
pub trait Proc: Send + Sync + 'static {
    /// Starts `command`.
    ///
    /// # Errors
    ///
    /// Returns an error if the program fails to start, for example because it is not found or
    /// not executable.
    fn spawn(&self, command: Command) -> io::Result<Process>;

    /// Starts `command` on a terminal of its own, `screen`, in a session that the terminal
    /// controls.
    ///
    /// # Errors
    ///
    /// Returns an error if no terminal opens, or the program fails to start.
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
    /// How the program ended, once it ends.
    pub status: BoxFuture<'static, io::Result<Exit>>,
}

impl fmt::Debug for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shown").finish_non_exhaustive()
    }
}

/// A started program.
pub struct Process {
    /// The standard input, closed when dropped.
    pub stdin: Pin<Box<dyn AsyncWrite + Send>>,
    /// The standard output.
    pub stdout: Pin<Box<dyn AsyncRead + Send>>,
    /// The standard error.
    pub stderr: Pin<Box<dyn AsyncRead + Send>>,
    /// How the program ended, once it ends.
    pub status: BoxFuture<'static, io::Result<Exit>>,
}

impl Process {
    /// Writes `input` to the program and returns its standard output. The program's standard
    /// input is written, and its standard error read, while the output is read, and neither
    /// outlives the output.
    ///
    /// After its last byte, the output ends with the error `input` ended with, if it did, as the
    /// program read only part of its input. Otherwise it ends with an error if the program exits
    /// with a status other than 0, which names the status and the last lines of standard error
    /// ([`tail`]), or if its standard input cannot be written or its status read. A program
    /// that stops reading its standard input ends the writing of it, as a program may exit
    /// before it reads all of it. If the output is dropped unread, the program is terminated,
    /// because its status is dropped with it.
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

/// A program's standard output being read, with the writing of its standard input and the
/// reading of its standard error beside it, and its status.
struct Reading {
    stdout: BoxStream<'static, schema::Result<Bytes>>,
    /// The writing of standard input and the reading of standard error.
    beside: Fuse<BoxFuture<'static, (Fed, String)>>,
    /// What `beside` returned, once it has.
    ended: Option<(Fed, String)>,
    status: BoxFuture<'static, io::Result<Exit>>,
}

/// How the writing of a program's standard input ended.
#[derive(Debug)]
enum Fed {
    /// The input ended, or the program stopped reading it.
    Whole,
    /// The input ended with this error.
    Ended(Error),
    /// Writing standard input failed otherwise.
    Failed(io::Error),
}

/// Writes `input` to `stdin`, then closes it.
async fn fed(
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

/// Reads `stderr` to its end, and returns its last lines ([`tail`]), with the error that ended
/// it, if one did, as the last.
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

/// Why a program's output ends with an error after its last byte.
#[derive(Debug, thiserror::Error)]
enum Failed {
    /// The program exited with a status other than 0, having written `output` last to standard
    /// error ([`tail`]).
    #[error(
        "the program {status}{}",
        if output.is_empty() { String::new() } else { format!(": {output}") }
    )]
    Exited {
        /// How the program ended.
        status: Exit,
        /// The last lines of its standard error.
        output: String,
    },
    /// Writing the program's standard input failed, other than by the program no longer
    /// reading it.
    #[error("failed to write standard input")]
    Stdin(#[source] io::Error),
    /// The program's exit status could not be read.
    #[error("failed to read the exit status")]
    Status(#[source] io::Error),
}

impl Transient for Failed {
    /// A program that exited is not run again; a status that could not be read may be read in
    /// another run, and standard input fails as its [`io::Error`] does.
    fn is_transient(&self) -> bool {
        match self {
            Failed::Exited { .. } => false,
            Failed::Stdin(error) => error.is_transient(),
            Failed::Status(_) => true,
        }
    }
}

/// Returns the bytes read from `read`, up to its end or its first error.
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

/// Returns `size` as a terminal takes it.
fn sized(size: Size) -> pty_process::Size {
    pty_process::Size::new(size.rows, size.columns)
}

/// Writes what is typed on `screen` to its terminal `pty`, which takes each size, until both end.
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

/// Returns how the process that ended with `status` ended: its exit status, or the signal that
/// terminated it.
///
/// # Errors
///
/// Returns an error if the status is neither, which a process that has ended does not report.
fn exit(status: std::process::ExitStatus) -> io::Result<Exit> {
    use std::os::unix::process::ExitStatusExt as _;
    let byte = |number: i32| u8::try_from(number).map_err(io::Error::other);
    match (status.code(), status.signal()) {
        (Some(code), _) => byte(code).map(Exit::Exited),
        (None, Some(signal)) => byte(signal).map(Exit::Signaled),
        (None, None) => Err(io::Error::other(format!("no exit status in {status}"))),
    }
}

/// The return type of `run`.
type Ran = Result<(StreamReader<u8>, StreamReader<u8>, FutureReader<Exit>), Error>;

/// Defines `locket:kernel/programs` in `linker`, backed by the programs of each importer's
/// [`State`], for those it is connected for ([`State::admits`]).
///
/// # Errors
///
/// Returns wasmtime's error if the interface is already defined.
pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    bindings::programs::add_to_linker::<State, Programs>(linker, |state: &mut State| state)
}

/// `locket:kernel/programs` as linked by bindgen, backed by the host's programs.
struct Programs;

impl HasData for Programs {
    type Data<'a> = &'a mut State;
}

impl bindings::programs::Host for &mut State {}

impl<T> bindings::programs::HostWithStore<T> for Programs {
    async fn run(
        accessor: &Accessor<T, Self>,
        program: String,
        command: bindings::programs::Command,
        mut stdin: StreamReader<u8>,
    ) -> wasmtime::Result<Ran> {
        let proc = accessor.with(|mut access| {
            let state = access.get();
            let admitted = state.admits(&PROGRAMS, &native::KERNEL, Some(&program));
            admitted.map(|()| Arc::clone(&state.proc))
        });
        let proc = match proc {
            Ok(proc) => proc,
            Err(refused) => {
                stdin.close_with(accessor)?;
                return Ok(Err(refused));
            }
        };
        let command = Command {
            program,
            arguments: command.arguments,
            environment: command.environment,
            directory: command.directory,
        };
        run(accessor, &*proc, command, stdin)
    }
}

/// Runs `command` through `proc`, writing to its standard input what the guest writes to
/// `stdin`.
///
/// # Errors
///
/// Returns an error if the streams cannot be created in the store.
fn run<T>(
    accessor: &Accessor<T, Programs>,
    proc: &dyn Proc,
    command: Command,
    mut stdin: StreamReader<u8>,
) -> wasmtime::Result<Ran> {
    let program = command.program.clone();
    let process = match proc.spawn(command) {
        Ok(process) => process,
        Err(error) => {
            stdin.close_with(accessor)?;
            return Ok(Err(Error::Reject(format!("`{program}`: {error}"))));
        }
    };
    accessor.with(|mut store| {
        stdin.pipe(&mut store, WriteConsumer::new(process.stdin))?;
        let stdout = reader(&mut store, process.stdout)?;
        let stderr = reader(&mut store, process.stderr)?;
        let status = FutureReader::new(&mut store, process.status)?;
        Ok(Ok((stdout, stderr, status)))
    })
}

/// Returns a stream of `store` that yields the bytes read from `read`, up to its end or its
/// first error.
fn reader(
    mut store: impl AsContextMut,
    read: Pin<Box<dyn AsyncRead + Send>>,
) -> wasmtime::Result<StreamReader<u8>> {
    let (stream, _) = pipe::into(&mut store, chunks(read), false)?;
    stream.try_into_stream_reader()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use tokio::io::{AsyncReadExt as _, DuplexStream};

    use super::*;

    /// Returns a process whose program is `program`, run as a task over pipes of 64 bytes: it
    /// reads its standard input from the first, writes its standard output and standard error to
    /// the others, and returns how it ended.
    fn process<F, Fut>(program: F) -> Process
    where
        F: FnOnce(DuplexStream, DuplexStream, DuplexStream) -> Fut,
        Fut: Future<Output = io::Result<Exit>> + Send + 'static,
    {
        let (stdin, input) = tokio::io::duplex(64);
        let (output, stdout) = tokio::io::duplex(64);
        let (errors, stderr) = tokio::io::duplex(64);
        let running = tokio::spawn(program(input, output, errors));
        Process {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Box::pin(stderr),
            status: Box::pin(async move { running.await.expect("the program does not panic") }),
        }
    }

    /// Returns `bytes` as an input of chunks of 10 bytes, ended by `ended` if it is `Some`.
    fn input(bytes: &[u8], ended: Option<Error>) -> BoxStream<'static, schema::Result<Bytes>> {
        let chunks = bytes
            .chunks(10)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)));
        let chunks: Vec<_> = chunks.chain(ended.map(Err)).collect();
        stream::iter(chunks).boxed()
    }

    /// A program that copies its standard input to its standard output once it has read all of
    /// it, and exits with status 0.
    async fn sorted(
        mut input: DuplexStream,
        mut output: DuplexStream,
        _: DuplexStream,
    ) -> io::Result<Exit> {
        let mut read = Vec::new();
        input.read_to_end(&mut read).await?;
        output.write_all(&read).await?;
        Ok(Exit::Exited(0))
    }

    #[tokio::test]
    async fn a_programs_input_is_written_while_its_output_is_read() {
        let bytes: Vec<u8> = (0..=255).cycle().take(1000).collect();
        let output = process(sorted).output(input(&bytes, None));
        let chunks: Vec<_> = output.collect().await;
        let read: schema::Result<Vec<Bytes>> = chunks.into_iter().collect();
        assert_eq!(read.map(|chunks| chunks.concat()), Ok(bytes));
    }

    /// Returns the terminal of a program, of 40 columns and 10 rows, on which `input` is typed.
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

    /// Returns `script`, run by the shell.
    fn script(script: &str) -> Command {
        Command {
            program: "/bin/sh".to_owned(),
            arguments: vec!["-c".to_owned(), script.to_owned()],
            environment: Vec::new(),
            directory: None,
        }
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
    async fn an_output_ends_with_the_error_its_input_ended_with() {
        let ended = Error::Retry("cut".to_owned());
        let output = process(sorted).output(input(b"partial", Some(ended.clone())));
        let chunks: Vec<_> = output.collect().await;
        assert_eq!(chunks.last(), Some(&Err(ended)));
    }

    #[tokio::test]
    async fn a_program_that_fails_ends_its_output_with_its_last_lines_of_standard_error() {
        let failing = |_, _, mut errors: DuplexStream| async move {
            for line in 0..30 {
                errors
                    .write_all(format!("line {line}\n").as_bytes())
                    .await?;
            }
            Ok(Exit::Exited(1))
        };
        let output = process(failing).output(input(b"", None));
        let chunks: Vec<_> = output.collect().await;
        let last: Vec<_> = (5..30).map(|line| format!("line {line}")).collect();
        let expected = format!("the program exited with status 1: {}", last.join("\n"));
        assert_matches!(chunks.as_slice(), [Err(Error::Reject(failed))] if *failed == expected);
    }
}
