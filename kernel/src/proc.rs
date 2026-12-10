//! [`Proc`]: the host's programs; and the native component `proc`, which serves
//! `locket:proc/proc` to a component, running the programs its grant names.
//!
//! A program runs with the environment the command states and the kernel's `PATH`, its standard
//! input fed from the component's stream, and its standard output, standard error and exit
//! status handed back as two streams and a future. Native code pipes a program the same way
//! ([`Process::output`]).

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
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, BufReader};
use tokio_util::io::ReaderStream;
use tracing::Instrument as _;
use wasmtime::AsContextMut;
use wasmtime::component::{Accessor, FutureReader, HasData, Linker, StreamReader};

use crate::bindings::component::types::Error as Failed;
use crate::pipe::WriteConsumer;
use crate::state::State;
use crate::{bindings, pipe};

/// Runs the host's programs.
pub trait Proc: Send + Sync + 'static {
    /// Starts `command`.
    ///
    /// # Errors
    ///
    /// Returns the error of a program that does not start: one not found, or not executable.
    fn spawn(&self, command: Command) -> io::Result<Process>;
}

impl<P: Proc + ?Sized> Proc for Arc<P> {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        (**self).spawn(command)
    }
}

/// A program to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// The program, by name, found on the kernel's `PATH`.
    pub program: String,
    /// Its arguments.
    pub arguments: Vec<String>,
    /// Its environment, beside `PATH`.
    pub environment: Vec<(String, String)>,
    /// The directory it runs in; the kernel's own where `None`.
    pub directory: Option<String>,
}

/// A program started.
pub struct Process {
    /// Its standard input, closed when dropped.
    pub stdin: Pin<Box<dyn AsyncWrite + Send>>,
    /// Its standard output.
    pub stdout: Pin<Box<dyn AsyncRead + Send>>,
    /// Its standard error.
    pub stderr: Pin<Box<dyn AsyncRead + Send>>,
    /// Its exit status, once it exits: its code, or 128 and the number of the signal that ended
    /// it.
    pub status: BoxFuture<'static, io::Result<i32>>,
}

impl Process {
    /// Feeds the program `input` and returns its standard output, which ends with an error where
    /// the program exits other than with status 0. Each line of its standard error is logged at
    /// debug level, in the current span. The program is ended where the output is dropped
    /// unread, as its status is.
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
            // An input that ends with an error closes standard input as its end does.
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

/// Returns the error a program's output ends with after its last byte, from its exit status:
/// none for status 0.
fn exited(status: io::Result<i32>) -> Option<Error> {
    match status {
        Ok(0) => None,
        Ok(status) => Some(Error::Reject(format!("exited with status {status}"))),
        Err(error) => Some(Error::Retry(format!(
            "failed to read the exit status: {error}"
        ))),
    }
}

/// Returns the bytes `read` reads, to its end or its first error.
fn chunks(read: Pin<Box<dyn AsyncRead + Send>>) -> BoxStream<'static, schema::Result<Bytes>> {
    let chunks = ReaderStream::new(read).map_err(|error| Error::Retry(error.to_string()));
    Box::pin(chunks)
}

impl fmt::Debug for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Process").finish_non_exhaustive()
    }
}

/// The host's programs, through `tokio::process`. A program is killed once its status is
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
            status: Box::pin(async move { child.wait().await.map(exit_code) }),
        })
    }
}

/// Returns the exit status of `status` as a shell reports it: its code, or 128 and the signal
/// that ended it.
fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt as _;
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .expect("a process ends by a code or a signal")
}

/// What `run` returns.
type Ran = Result<(StreamReader<u8>, StreamReader<u8>, FutureReader<i32>), Failed>;

/// What `proc` holds for one importer: the programs its grant names, and the host's programs.
#[derive(Clone)]
pub(crate) struct Granted {
    programs: Arc<[String]>,
    proc: Arc<dyn Proc>,
}

impl Granted {
    /// Returns what `proc` holds for an importer granted `programs`, run through `proc`.
    pub(crate) fn new(programs: &[String], proc: Arc<dyn Proc>) -> Granted {
        Granted {
            programs: programs.into(),
            proc,
        }
    }
}

/// Defines `locket:proc/proc` in `linker`, over what `proc` holds for each importer.
///
/// # Errors
///
/// Returns wasmtime's error where `linker` defines the interface already.
pub(crate) fn add_to_linker(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    bindings::proc::proc::add_to_linker::<State, Programs>(linker, |state: &mut State| &state.proc)
}

/// `locket:proc/proc` as bindgen links it: over what `proc` holds for the importer.
struct Programs;

impl HasData for Programs {
    type Data<'a> = &'a Granted;
}

impl bindings::proc::proc::Host for &Granted {}

impl<T> bindings::proc::proc::HostWithStore<T> for Programs {
    async fn run(
        accessor: &Accessor<T, Self>,
        command: bindings::proc::proc::Command,
        stdin: StreamReader<u8>,
    ) -> wasmtime::Result<Ran> {
        let granted = accessor.with(|mut access| access.get().clone());
        run(accessor, &granted, command, stdin)
    }
}

/// Runs `command` through `proc` where `granted` names its program, its standard input written
/// from `stdin` as the guest writes it.
///
/// # Errors
///
/// Returns an error where the streams cannot be made in the store.
fn run<T>(
    accessor: &Accessor<T, Programs>,
    granted: &Granted,
    command: bindings::proc::proc::Command,
    mut stdin: StreamReader<u8>,
) -> wasmtime::Result<Ran> {
    if !granted.programs.contains(&command.program) {
        stdin.close_with(accessor)?;
        let refused = format!("program `{}` is not granted", command.program);
        return Ok(Err(Failed::Reject(refused)));
    }
    let program = command.program.clone();
    let command = Command {
        program: command.program,
        arguments: command.arguments,
        environment: command.environment,
        directory: command.directory,
    };
    let process = match granted.proc.spawn(command) {
        Ok(process) => process,
        Err(error) => {
            stdin.close_with(accessor)?;
            return Ok(Err(Failed::Reject(format!("`{program}`: {error}"))));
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

/// Returns a stream of `store` of the bytes `read` reads, to its end or its first error.
fn reader(
    mut store: impl AsContextMut,
    read: Pin<Box<dyn AsyncRead + Send>>,
) -> wasmtime::Result<StreamReader<u8>> {
    let (stream, _) = pipe::into(&mut store, chunks(read), false)?;
    stream.try_into_stream_reader()
}
