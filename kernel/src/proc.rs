//! [`Proc`]: the host's programs, and `locket:proc/proc`, which runs those a component's grant
//! names.
//!
//! A program runs with the environment the command states and the kernel's `PATH`, its standard
//! input fed from the component's stream, and its standard output, standard error and exit
//! status handed back as two streams and a future.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;

use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite};
use wasmtime::component::{Accessor, FutureReader, StreamReader};

use crate::bindings::{self, HostWithStore, ProcHost};
use crate::state::{HasState, State};
use crate::streams::{ReadProducer, WriteConsumer};

/// Runs the host's programs.
pub trait Proc: Send + Sync + 'static {
    /// Starts `command`.
    ///
    /// # Errors
    ///
    /// Returns the error of a program that does not start: one not found, or not executable.
    fn spawn(&self, command: Command) -> io::Result<Process>;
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
pub struct System;

impl Proc for System {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        let program = found(&command.program).unwrap_or_else(|| PathBuf::from(&command.program));
        let mut process = tokio::process::Command::new(program);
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

/// Returns the file the program `name` is on the kernel's `PATH`, by its path there, which the
/// program is run as.
fn found(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|file| file.is_file())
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
type Ran = Result<(StreamReader<u8>, StreamReader<u8>, FutureReader<i32>), bindings::Error>;

impl ProcHost for &mut State {}

impl HostWithStore<State> for HasState {
    async fn run(
        accessor: &Accessor<State, Self>,
        command: bindings::Command,
        mut stdin: StreamReader<u8>,
    ) -> wasmtime::Result<Ran> {
        let (granted, proc) = accessor.with(|mut access| {
            let state = access.get();
            (
                state.programs.contains(&command.program),
                state.proc.clone(),
            )
        });
        if !granted {
            stdin.close_with(accessor)?;
            let refused = format!("program `{}` is not granted", command.program);
            return Ok(Err(bindings::Error::Reject(refused)));
        }
        let program = command.program.clone();
        let command = Command {
            program: command.program,
            arguments: command.arguments,
            environment: command.environment,
            directory: command.directory,
        };
        let process = match proc.spawn(command) {
            Ok(process) => process,
            Err(error) => {
                stdin.close_with(accessor)?;
                return Ok(Err(bindings::Error::Reject(format!(
                    "`{program}`: {error}"
                ))));
            }
        };
        accessor.with(|mut store| {
            stdin.pipe(&mut store, WriteConsumer::new(process.stdin))?;
            let stdout = StreamReader::new(&mut store, ReadProducer::new(process.stdout))?;
            let stderr = StreamReader::new(&mut store, ReadProducer::new(process.stderr))?;
            let status = FutureReader::new(&mut store, process.status)?;
            Ok(Ok((stdout, stderr, status)))
        })
    }
}
