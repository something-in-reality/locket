//! [`Proc`]: the host's programs, and `locket:kernel/proc`, the grant through which a component
//! runs the programs its grant lists.
//!
//! A program runs with the environment specified by the command and the kernel's `PATH`. Its
//! standard input is read from the component's stream, and its standard output, standard error
//! and exit status are returned as two streams and a future. Native code connects a program the
//! same way ([`Process::output`]).

use std::fmt;
use std::io;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use schema::Error;
use schema::kernel::Exit;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, BufReader};
use tokio_util::io::ReaderStream;
use tracing::Instrument as _;
use wasmtime::AsContextMut;
use wasmtime::component::{Accessor, FutureReader, HasData, Linker, StreamReader};

use crate::bindings::proc::Command;
use crate::pipe::WriteConsumer;
use crate::state::State;
use crate::{bindings, pipe};

/// Runs the host's programs.
pub trait Proc: Send + Sync + 'static {
    /// Starts `command`.
    ///
    /// # Errors
    ///
    /// Returns an error if the program fails to start, for example because it is not found or
    /// not executable.
    fn spawn(&self, command: Command) -> io::Result<Process>;
}

impl<P: Proc + ?Sized> Proc for Arc<P> {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        (**self).spawn(command)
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
    /// Writes `input` to the program and returns its standard output, which ends with an error
    /// if the program exits with a status other than 0. Each line of its standard error is logged
    /// at debug level in the current span. If the output is dropped unread, the program is
    /// terminated, because its status is dropped with it.
    pub fn output(
        self,
        input: BoxStream<'static, schema::Result<Bytes>>,
    ) -> BoxStream<'static, schema::Result<Bytes>> {
        let Process {
            mut stdin,
            stdout,
            stderr,
            status,
        } = self;
        let fed = async move {
            // If the input ends with an error, standard input is closed as if the input ended.
            let mut input = tokio_util::io::StreamReader::new(input.map_err(io::Error::other));
            if let Err(error) = tokio::io::copy(&mut input, &mut stdin).await {
                tracing::debug!(%error, "input ended");
            }
        };
        tokio::spawn(fed.in_current_span());
        let logged = async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!("{line}");
            }
        };
        tokio::spawn(logged.in_current_span());
        let end = stream::once(async move { exited(status.await).map(Err) });
        Box::pin(chunks(stdout).chain(end.filter_map(std::future::ready)))
    }
}

/// Returns the error that a program's output ends with after its last byte, based on how it
/// ended, or `None` where it exited with status 0.
fn exited(status: io::Result<Exit>) -> Option<Error> {
    match status {
        Ok(status) if status.success() => None,
        Ok(status) => Some(Error::Reject(format!("the program {status}"))),
        Err(error) => Some(Error::Retry(format!(
            "failed to read the exit status: {error}"
        ))),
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

/// The state `proc` keeps for one importer: the programs listed in its grant, and the host's
/// programs.
#[derive(Clone)]
pub(crate) struct Granted {
    programs: Arc<[String]>,
    proc: Arc<dyn Proc>,
}

impl Granted {
    /// Returns the state for an importer granted `programs`, which are run through `proc`.
    pub(crate) fn new(programs: &[String], proc: Arc<dyn Proc>) -> Granted {
        Granted {
            programs: programs.into(),
            proc,
        }
    }
}

/// Defines `locket:kernel/proc` in `linker`, backed by the [`Granted`] state of each importer.
///
/// # Errors
///
/// Returns wasmtime's error if `linker` already defines the interface.
pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    bindings::proc::add_to_linker::<State, Programs>(linker, |state: &mut State| &state.proc)
}

/// `locket:kernel/proc` as linked by bindgen, backed by the importer's [`Granted`] state.
struct Programs;

impl HasData for Programs {
    type Data<'a> = &'a Granted;
}

impl bindings::proc::Host for &Granted {}

impl<T> bindings::proc::HostWithStore<T> for Programs {
    async fn run(
        accessor: &Accessor<T, Self>,
        command: Command,
        stdin: StreamReader<u8>,
    ) -> wasmtime::Result<Ran> {
        let granted = accessor.with(|mut access| access.get().clone());
        run(accessor, &granted, command, stdin)
    }
}

/// Runs `command` through `proc` if `granted` lists its program, writing to its standard input
/// what the guest writes to `stdin`.
///
/// # Errors
///
/// Returns an error if the streams cannot be created in the store.
fn run<T>(
    accessor: &Accessor<T, Programs>,
    granted: &Granted,
    command: Command,
    mut stdin: StreamReader<u8>,
) -> wasmtime::Result<Ran> {
    if !granted.programs.contains(&command.program) {
        stdin.close_with(accessor)?;
        let refused = format!(
            "permission denied: program `{}` is not granted",
            command.program
        );
        return Ok(Err(Error::Reject(refused)));
    }
    let program = command.program.clone();
    let process = match granted.proc.spawn(command) {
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
