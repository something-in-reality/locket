//! The library that locket components are written against: the bindings of the interfaces that they
//! import, and on top of them [settings](setting), [declarations](fn@declarations), a controller's [part](parts) of them,
//! [topics](Topic), [programs](Process) and [files](filesystem). The types that a component signs,
//! logs or sends are those of [`schema`].
//!
//! `wit/` is the one root of locket's WIT, which every generator reads. A component's own bindings
//! take these with wit-bindgen's `with`, so its exports use their types. They compile on every
//! target, and call the host only on WebAssembly, so a component's logic is checked and tested
//! natively.

use std::collections::VecDeque;
use std::error::Error as StdError;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};

use wit_bindgen::{StreamReader, StreamWriter};

pub use schema;
use schema::Transient;
use schema::nix::{Exited, LINES, tail};
pub use schema::programs::Command;
use schema::programs::Output;

#[expect(
    missing_docs,
    reason = "wit-bindgen generates the items and documents what the WIT documents"
)]
mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:guest;

            world guest {
                import locket:database/read@3.0.0;
                import locket:database/write@3.0.0;
                import locket:programs/unsafe@3.0.0;
                import locket:key/derive@3.0.0;
                import locket:key/open@3.0.0;
                import locket:kernel/host@3.0.0;
                import locket:controller/resources@4.0.0;
            }
        "#,
        path: ["wit"],
        with: {
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "locket:kernel/types@3.0.0/error": ::schema::Error,
            "locket:kernel/types@3.0.0/exit": ::schema::kernel::Exit,
            "locket:controller/types@4.0.0/part": ::schema::controller::Part,
            "locket:programs/types@3.0.0/output": ::schema::programs::Output,
            "locket:programs/unsafe@3.0.0/command": ::schema::programs::Command,
        },
        generate_all,
    });
}

pub use bindings::locket::controller::resources;
pub use bindings::locket::database;
pub use bindings::locket::kernel::host;
pub use bindings::locket::key;

/// `locket:programs/unsafe`, which runs any program of the host, as `root`.
pub mod programs {
    pub use crate::bindings::locket::programs::unsafe_::*;
}

/// `locket:controller/types`, which are those of [`schema::controller`].
pub mod controller {
    pub use schema::controller::*;
}

/// `locket:kernel/types`. Its `error` is [`schema::Error`] itself, so an export returns a
/// [`schema::Result`] and `?` converts the error of what it calls.
pub mod types {
    pub use crate::bindings::locket::kernel::types::*;
    pub use schema::Error;
    pub use schema::kernel::Exit;
}

mod declarations;
mod error;
pub mod filesystem;
mod parts;
pub mod sockets;
mod topic;

pub use declarations::{Declarations, Declared, answered, declarations};
pub use error::{Error, Result};
pub use parts::parts;
pub use topic::{Contents, Database, End, Followed, Pages, Topic, Writer};

use bindings::{wit_future, wit_stream};

/// The delay doubles with each failure.
const RETRIES: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(5 * 60))
    .without_max_times();

/// Runs `round` until it succeeds or fails for good, with a longer wait after each transient
/// failure, which is written to standard error after `what`.
pub async fn retry<T, E, F, Fut>(what: &str, round: F) -> std::result::Result<T, E>
where
    E: Transient,
    F: FnMut() -> Fut,
    Fut: Future<Output = std::result::Result<T, E>>,
{
    round
        .retry(RETRIES)
        .sleep(sleep)
        .when(E::is_transient)
        .notify(|error, wait| {
            eprintln!(
                "{what} failed: {}; again in {wait:?}",
                schema::Report::new(error)
            );
        })
        .await
}

/// Waits `duration` on `wasi:clocks`.
pub async fn sleep(duration: Duration) {
    let nanoseconds = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
    wasip3::clocks::monotonic_clock::wait_for(nanoseconds).await;
}

/// Returns the setting `name` of the component, a variable of its environment.
pub fn setting<T>(name: &str) -> Result<T>
where
    T: FromStr,
    T::Err: StdError + Send + Sync + 'static,
{
    optional_setting(name)?.ok_or_else(|| Error::Unset(name.to_owned()))
}

/// Returns the setting `name` of the component, or `None` if it has no such setting.
pub fn optional_setting<T>(name: &str) -> Result<Option<T>>
where
    T: FromStr,
    T::Err: StdError + Send + Sync + 'static,
{
    let value = std::env::var(name).ok();
    let parse = |value: String| {
        value.parse().map_err(|error| Error::Setting {
            name: name.to_owned(),
            source: Box::new(error),
        })
    };
    value.map(parse).transpose()
}

/// The most of a line of standard error.
const LINE: usize = 64 * 1024;

/// A program that runs on the host, as `root`, until this is dropped.
pub struct Process {
    program: String,
    output: StreamReader<Output>,
    stdout: StreamWriter<u8>,
    cause: fn(&str) -> Option<String>,
}

impl fmt::Debug for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Process")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

impl Process {
    /// Starts `command`, with an empty standard input if `stdin` is `None`, and returns it and its
    /// standard output, which is written while the program is [waited](Process::wait) for. A
    /// program whose `stdin` is cut short is ended before it reads an end.
    pub async fn start(
        command: Command,
        stdin: Option<types::Contents>,
    ) -> Result<(Process, StreamReader<u8>)> {
        let stdin = stdin.unwrap_or_else(|| {
            let ((_, stdin), (_, end)) = (wit_stream::new(), wit_future::new(|| Ok(())));
            (stdin, end)
        });
        let program = command.program.clone();
        let output = programs::run(command, stdin).await?;
        let (stdout, printed) = wit_stream::new();
        let process = Process {
            program,
            output,
            stdout,
            cause: |line| Some(line.to_owned()),
        };
        Ok((process, printed))
    }

    /// Returns the program, whose failure is told by what `cause` returns of each line of its
    /// standard error.
    #[must_use]
    pub fn told_by(self, cause: fn(&str) -> Option<String>) -> Process {
        Process { cause, ..self }
    }

    /// Runs `command` until it exits, and returns its standard output.
    pub async fn output(command: Command) -> Result<Vec<u8>> {
        let (process, stdout) = Process::start(command, None).await?;
        process.read(stdout).await
    }

    /// Waits for the program to exit, and returns what `stdout` holds.
    pub async fn read(self, stdout: StreamReader<u8>) -> Result<Vec<u8>> {
        let (stdout, waited) = futures::join!(stdout.collect(), self.wait());
        waited?;
        Ok(stdout)
    }

    /// Waits for the program to exit, and returns the last lines of the cause if it fails. It is
    /// ended where nobody reads its standard output any more.
    pub async fn wait(self) -> Result<()> {
        let Process {
            program,
            mut output,
            mut stdout,
            cause,
        } = self;
        let mut causes = VecDeque::with_capacity(LINES);
        let mut keep = |lines: Vec<u8>| {
            for cause in String::from_utf8_lossy(&lines).lines().filter_map(cause) {
                causes.truncate(LINES - 1);
                causes.push_front(cause);
            }
        };
        let mut read = Vec::new();
        let status = loop {
            match output.next().await {
                Some(Output::Stdout(bytes)) => {
                    if !stdout.write_all(bytes).await.is_empty() {
                        return Err(Error::Unread);
                    }
                }
                Some(Output::Stderr(bytes)) => {
                    read.extend(bytes);
                    let line = read.iter().rposition(|byte| *byte == b'\n');
                    let lines = match line {
                        Some(end) => end + 1,
                        None if read.len() < LINE => 0,
                        None => read.len(),
                    };
                    keep(read.drain(..lines).collect());
                }
                Some(Output::Ended(status)) => break status,
                None => {
                    let cut = format!("`{program}` was cut off before it ended");
                    return Err(schema::Error::Retry(cut).into());
                }
            }
        };
        keep(read);
        if status.success() {
            return Ok(());
        }
        Err(Error::Exited(Exited {
            program,
            status,
            output: tail(causes.iter().rev().map(String::as_str)),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{Contents, Declarations, Followed, Process, Topic, Writer};
    use schema::declaration::Envelope;

    #[test]
    fn every_handle_is_send_so_a_routers_handler_holds_it_across_an_await() {
        fn send<T: Send>() {}
        send::<Topic<Envelope>>();
        send::<Followed<Envelope>>();
        send::<Contents>();
        send::<Writer>();
        send::<Process>();
        send::<Declarations>();
    }
}
