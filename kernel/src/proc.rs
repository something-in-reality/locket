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
use locket::declaration::Declaration;
use locket::interface::PROC;
use locket::{Error, Placement, Principal, native};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio_util::io::ReaderStream;
use wasmtime::AsContextMut;
use wasmtime::component::{Accessor, FutureReader, Linker, StreamReader};

use crate::link::Message;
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
type Ran = Result<(StreamReader<u8>, StreamReader<u8>, FutureReader<i32>), bindings::Error>;

/// The native component `proc`: `locket:proc/proc` through a [`Proc`].
pub(crate) struct Runner(pub(crate) Arc<dyn Proc>);

impl crate::Native for Runner {
    fn name(&self) -> &str {
        native::PROC
    }

    fn link(
        &self,
        linker: &mut Linker<State>,
        importer: &Placement,
        declaration: &Declaration,
    ) -> wasmtime::Result<()> {
        let component = declaration.components.get(importer.component.as_str());
        let granted: Arc<[String]> = component
            .map_or_else(Vec::new, |c| c.grants.proc.clone())
            .into();
        let proc = self.0.clone();
        linker.instance(PROC)?.func_wrap_concurrent(
            "run",
            move |accessor: &Accessor<State>,
                  (command, stdin): (bindings::Command, StreamReader<u8>)| {
                let (granted, proc) = (granted.clone(), proc.clone());
                Box::pin(async move { Ok((run(accessor, &granted, &*proc, command, stdin)?,)) })
            },
        )
    }

    fn handle(&self, _: Principal, _: Message) -> BoxFuture<'static, locket::Result<Message>> {
        Box::pin(async {
            Err(Error::Reject(
                "`proc` is reached through its interface".into(),
            ))
        })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Runs `command` through `proc` where `granted` names its program, fed `stdin`.
///
/// # Errors
///
/// Returns an error where the streams cannot be made in the store.
fn run(
    accessor: &Accessor<State>,
    granted: &[String],
    proc: &dyn Proc,
    command: bindings::Command,
    mut stdin: StreamReader<u8>,
) -> wasmtime::Result<Ran> {
    if !granted.contains(&command.program) {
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
        let stdin = stdin.try_into_stream_any(&mut store)?;
        let mut input = pipe::out_of(&mut store, stdin, None)?;
        let mut writer = process.stdin;
        tokio::spawn(async move {
            while let Some(Ok(chunk)) = input.next().await {
                if writer.write_all(&chunk).await.is_err() {
                    break;
                }
            }
        });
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
