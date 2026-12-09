//! [`Proc`]: the host's programs; and the native component `proc`, which serves
//! `locket:proc/proc` to a component, running the programs its grant names.
//!
//! A program runs with the environment the command states and the kernel's `PATH`, its standard
//! input fed from the component's stream, and its standard output, standard error and exit
//! status handed back as two streams and a future.

use std::fmt;
use std::io;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use schema::{Error, native};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::io::ReaderStream;
use wasmtime::AsContextMut;
use wasmtime::component::{Accessor, FutureReader, HasData, StreamReader};

use crate::bindings::component::types::Error as Failed;
use crate::pipe::WriteConsumer;
use crate::state::{Importer, State};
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

/// The native component `proc`: `locket:proc/proc` through a [`Proc`].
pub(crate) struct Runner(pub(crate) Arc<dyn Proc>);

impl crate::Native for Runner {
    const NAME: &'static str = native::PROC;

    fn link(&self, importer: &mut Importer<'_>) -> wasmtime::Result<()> {
        importer.slot(Granted {
            programs: importer.component.grants.proc.clone().into(),
            proc: self.0.clone(),
        });
        bindings::proc::proc::add_to_linker::<State, Programs>(importer.linker, granted)
    }
}

/// What `proc` holds for one importer: the programs its grant names, and the host's programs.
#[derive(Clone)]
struct Granted {
    programs: Arc<[String]>,
    proc: Arc<dyn Proc>,
}

/// Returns what `proc` holds for the importer whose state is `state`.
fn granted(state: &mut State) -> &Granted {
    state.slot::<Granted>().1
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
    let chunks =
        ReaderStream::new(read).map(|chunk| chunk.map_err(|e| Error::Retry(e.to_string())));
    let (stream, _) = pipe::into(&mut store, Box::pin(chunks), false)?;
    stream.try_into_stream_reader()
}
