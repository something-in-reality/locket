//! Programs of the host through `locket:proc`: a [`Child`] whose standard error is read as it
//! runs, and nix's command line.
//!
//! A component's grant `proc` names each program it runs.

use std::fmt;

use locket::Process;
use locket::proc::proc::Command;
use wit_bindgen::{FutureReader, JoinHandle, StreamReader, StreamResult};

use crate::log::{Building, Log};
use crate::{Error, Result};

/// The program nix.
pub const NIX: &str = "nix";

/// The bytes one read of standard error asks for.
const READ: usize = 64 * 1024;

/// Returns the command that runs `program` with `arguments`, in the kernel's directory and
/// environment.
pub fn command(program: &str, arguments: impl IntoIterator<Item = String>) -> Command {
    Command {
        program: program.to_owned(),
        arguments: arguments.into_iter().collect(),
        environment: Vec::new(),
        directory: None,
    }
}

/// Returns the command that runs [`NIX`] with `arguments`, its feature `nix-command` enabled and
/// its log written as `internal-json`, which a [`Child`] reads.
pub fn nix(arguments: impl IntoIterator<Item = String>) -> Command {
    let options = [
        "--extra-experimental-features",
        "nix-command",
        "--log-format",
        "internal-json",
    ];
    command(NIX, options.map(str::to_owned).into_iter().chain(arguments))
}

/// A program running: its standard error read a line at a time as nix's [`Log`]. Its standard
/// output is its caller's, handed back as it starts.
pub struct Child {
    program: String,
    /// Its standard error; `None` once it ends.
    stderr: Option<StreamReader<u8>>,
    /// The bytes of standard error read and not yet a line.
    read: Vec<u8>,
    log: Log,
    status: FutureReader<i32>,
}

impl fmt::Debug for Child {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Child")
            .field("program", &self.program)
            .field("log", &self.log)
            .finish_non_exhaustive()
    }
}

impl Child {
    /// Starts `command`, fed `stdin` where given and else with its standard input closed; returns
    /// it and its standard output.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] where the program does not start: the component's grant does
    /// not name it, or `proc` refuses it now.
    pub async fn spawn(
        command: Command,
        stdin: Option<StreamReader<u8>>,
    ) -> Result<(Child, StreamReader<u8>)> {
        let program = command.program.clone();
        let (stdout, stderr, status) = match stdin {
            Some(stdin) => {
                let ran = locket::proc::proc::run(command, stdin).await;
                ran.map_err(locket::schema::Error::from)?
            }
            None => {
                let process = Process::start(command).await?;
                (process.stdout, process.stderr, process.status)
            }
        };
        let child = Child {
            program,
            stderr: Some(stderr),
            read: Vec::new(),
            log: Log::default(),
            status,
        };
        Ok((child, stdout))
    }

    /// Returns the next thing its standard error reports of a build; `None` once it ends.
    pub async fn next(&mut self) -> Option<Building> {
        loop {
            let line = self.line().await?;
            if let Some(building) = self.log.read(&line) {
                return Some(building);
            }
        }
    }

    /// Waits for it to exit, reading the rest of its standard error.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exited`] with what its standard error reported last where it exits with
    /// a status other than 0.
    pub async fn wait(mut self) -> Result<()> {
        while self.next().await.is_some() {}
        let status = self.status.await;
        if status == 0 {
            return Ok(());
        }
        Err(Error::Exited {
            program: self.program,
            status,
            cause: self.log.cause(),
        })
    }

    /// Returns the next line of its standard error, without its line ending; `None` once it
    /// ends.
    async fn line(&mut self) -> Option<String> {
        loop {
            if let Some(end) = self.read.iter().position(|&byte| byte == b'\n') {
                let line: Vec<u8> = self.read.drain(..=end).collect();
                return Some(String::from_utf8_lossy(&line[..end]).into_owned());
            }
            let Some(stderr) = &mut self.stderr else {
                let rest = std::mem::take(&mut self.read);
                return (!rest.is_empty()).then(|| String::from_utf8_lossy(&rest).into_owned());
            };
            let (result, chunk) = stderr.read(Vec::with_capacity(READ)).await;
            self.read.extend_from_slice(&chunk);
            if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                self.stderr = None;
            }
        }
    }
}

/// Runs `command` to its exit, its standard input closed, and returns its standard output.
///
/// # Errors
///
/// As [`Child::spawn`] and [`Child::wait`].
pub async fn output(command: Command) -> Result<Vec<u8>> {
    let (child, stdout) = Child::spawn(command, None).await?;
    let stdout: JoinHandle<Vec<u8>> = wit_bindgen::spawn_local(stdout.collect());
    child.wait().await?;
    Ok(stdout.await.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn nix_runs_with_its_command_line_enabled_and_its_log_as_json() {
        let command = nix([
            "copy".to_owned(),
            "--to".to_owned(),
            "file:///cache".to_owned(),
        ]);
        assert_eq!(command.program, NIX);
        expect![[r#"
            [
                "--extra-experimental-features",
                "nix-command",
                "--log-format",
                "internal-json",
                "copy",
                "--to",
                "file:///cache",
            ]
        "#]]
        .assert_debug_eq(&command.arguments);
    }
}
