//! Programs of the host through `locket:proc`: a [`Child`] whose standard error is read as it
//! runs, and nix's command line.
//!
//! A component's grant `proc` names each program it runs.

use std::fmt;

use locket::guest::Process;
use locket::guest::proc::proc::Command;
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

/// A program running: its standard error read a line at a time as nix's [`Log`], and its
/// standard output collected.
pub struct Child {
    program: String,
    /// Its standard error; `None` once it ends.
    stderr: Option<StreamReader<u8>>,
    /// The bytes of standard error read and not yet a line.
    read: Vec<u8>,
    log: Log,
    stdout: JoinHandle<Vec<u8>>,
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
    /// Starts `command`, its standard input closed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Locket`] where the program does not start: the component's grant does
    /// not name it, or `proc` refuses it now.
    pub async fn spawn(command: Command) -> Result<Child> {
        let program = command.program.clone();
        let process = Process::start(command).await?;
        Ok(Child {
            program,
            stderr: Some(process.stderr),
            read: Vec::new(),
            log: Log::default(),
            stdout: wit_bindgen::spawn_local(process.stdout.collect()),
            status: process.status,
        })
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

    /// Waits for it to exit, reading the rest of its standard error, and returns its standard
    /// output.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exited`] with what its standard error reported last where it exits with
    /// a status other than 0.
    pub async fn wait(mut self) -> Result<Vec<u8>> {
        while self.next().await.is_some() {}
        let status = self.status.await;
        let stdout = self.stdout.await.unwrap_or_default();
        if status == 0 {
            return Ok(stdout);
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

/// Runs `command` to its exit, and returns its standard output.
///
/// # Errors
///
/// As [`Child::spawn`] and [`Child::wait`].
pub async fn output(command: Command) -> Result<Vec<u8>> {
    Child::spawn(command).await?.wait().await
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
