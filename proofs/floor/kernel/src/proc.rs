//! `locket:proc/programs` over `tokio::process`: a program its grant names runs with its standard
//! input fed from the guest's stream, and its standard output, standard error and exit status
//! handed back as two streams and a future.

use std::process::Stdio;

use wasmtime::component::{Accessor, FutureReader, StreamReader};

use crate::bindings::locket::plug::types::Refusal;
use crate::bindings::locket::proc::programs::{Command, Host, HostWithStore};
use crate::streams::{ReadProducer, WriteConsumer, exit_code};
use crate::{Kernel, State};

/// What `run` answers.
type Ran = Result<(StreamReader<u8>, StreamReader<u8>, FutureReader<i32>), Refusal>;

impl Host for &mut State {}

impl HostWithStore<State> for Kernel {
    async fn run(
        accessor: &Accessor<State, Self>,
        command: Command,
        mut stdin: StreamReader<u8>,
    ) -> wasmtime::Result<Ran> {
        let granted = accessor.with(|mut access| access.get().programs.contains(&command.program));
        if !granted {
            stdin.close_with(accessor)?;
            let refused = format!("program `{}` is not granted", command.program);
            return Ok(Err(Refusal::Reject(refused)));
        }
        let mut process = tokio::process::Command::new(&command.program);
        process
            .args(&command.arguments)
            .env_clear()
            .envs(command.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(directory) = &command.directory {
            process.current_dir(directory);
        }
        // A program is named, not a path: it is found on the kernel's own `PATH`.
        if let Some(path) = std::env::var_os("PATH") {
            process.env("PATH", path);
        }
        let mut child = match process.spawn() {
            Ok(child) => child,
            Err(error) => {
                stdin.close_with(accessor)?;
                return Ok(Err(Refusal::Reject(format!("`{}`: {error}", command.program))));
            }
        };
        let input = child.stdin.take().expect("standard input is piped");
        let output = child.stdout.take().expect("standard output is piped");
        let error = child.stderr.take().expect("standard error is piped");
        accessor.with(|mut store| {
            stdin.pipe(&mut store, WriteConsumer::new(input))?;
            let stdout = StreamReader::new(&mut store, ReadProducer::new(output))?;
            let stderr = StreamReader::new(&mut store, ReadProducer::new(error))?;
            let status = FutureReader::new(&mut store, async move {
                child.wait().await.map(exit_code)
            })?;
            Ok(Ok((stdout, stderr, status)))
        })
    }
}
