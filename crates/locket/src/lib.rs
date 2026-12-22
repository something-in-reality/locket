//! The library that locket components are written against.
//!
//! A component is defined by its world: the interfaces it imports and exports, as typed WIT in
//! the style of WASI 0.3. Locket's WIT is one root, `wit/`: the package `locket:kernel` (the
//! `error` and `contents` of `types` that every request shares, `identity`, `proc`, and the
//! kernel's own `host`) in `wit/kernel.wit`, and in `wit/deps/` the packages it and every
//! component resolve against: `locket:database`, which `database` serves, the providers'
//! `locket:infrastructure`, locket's other packages, and WASI. Every generator reads this root.
//! The types that a component signs, logs or sends are defined in [`schema`], which this crate
//! re-exports.
//!
//! [`database`], [`programs`], [`key`], [`types`] and [`config`] are the wit-bindgen bindings
//! of `locket:database`, `locket:kernel/programs`, `locket:key`,
//! `locket:kernel/types` and `wasi:config/store`. A component's own bindings refer to them with
//! wit-bindgen's `with` option, so its exports use their types.
//!
//! [`setting`] reads and parses a setting from `wasi:config`. [`declarations`] follows the
//! declarations that the host's kernel stores, signed by the locket's key, through
//! `locket:kernel/host`, as a stream: the newest, then each newer one.
//!
//! [`Database`] is `locket:database`, the database's operations ([`schema::database::Database`]).
//! On top of it, a [`Topic`] is a topic of one [`Event`](schema::Event) type: its events are
//! appended, and read as a [`Subscription`], which yields the current state of the topic followed
//! by its changes, and which a [`Table`](schema::database::Table) folds to the newest event of each
//! key; [`Followed`] is a subscription together with its table. A component that acts on a topic
//! subscribes to it from its `wasi:cli/run`. Each event is stored as its postcard encoding, and
//! may carry a body of any size, whose bytes are [`Contents`], written through a [`Writer`].
//!
//! A [`Process`] is a program on the host, started through `locket:kernel/programs`;
//! [`Process::output`] runs one to its end.
//!
//! [`retry`] runs a round of a component's work again after each transient failure, with
//! `backon`'s exponential backoff on `wasi:clocks` ([`sleep`]).
//!
//! [`filesystem`] opens a directory below the component's preopened directories: `/state`, with
//! the grant `state`, and `/`, with the grant `unsafe`.
//!
//! Each operation of this crate fails with its [`Error`], which classifies itself as transient
//! ([`schema::Transient`]), so that `?` converts it to the WIT's [`schema::Error`] in an export.
//!
//! The bindings compile on every target but call the host only on WebAssembly, so a component's
//! logic and glue code can be checked and unit-tested natively.

use std::collections::VecDeque;
use std::error::Error as StdError;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};

use wit_bindgen::{FutureReader, StreamReader, StreamResult};

pub use schema;
use schema::Transient;
use schema::kernel::Exit;
use schema::nix::{Exited, tail};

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
                import locket:kernel/programs@3.0.0;
                import locket:key/derive@1.0.0;
                import locket:key/open@1.0.0;
                import locket:key/token@1.0.0;
                import locket:kernel/host@3.0.0;
                import wasi:config/store@0.2.0-rc.1;
            }
        "#,
        path: ["wit"],
        with: {
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "locket:kernel/types@3.0.0/error": ::schema::Error,
            "locket:kernel/types@3.0.0/exit": ::schema::kernel::Exit,
        },
        generate_all,
    });
}

pub use bindings::locket::database;
pub use bindings::locket::kernel::{host, programs};
pub use bindings::locket::key;

/// `locket:kernel/types`, which a component's bindings take with wit-bindgen's `with`: its `error`
/// is [`schema::Error`] itself, so an export returns a [`schema::Result`] and `?` converts what it
/// calls, and its `exit` is [`schema::kernel::Exit`].
pub mod types {
    pub use crate::bindings::locket::kernel::types::*;
    pub use schema::Error;
    pub use schema::kernel::Exit;
}
pub use bindings::wasi::config;

mod declarations;
mod error;
pub mod filesystem;
pub mod sockets;
mod topic;

pub use declarations::{Declarations, Declared, declarations};
pub use error::{Error, Result};
pub use topic::{Contents, Database, End, Followed, Items, Subscription, Topic, Writer};

use bindings::wit_stream;

/// The delays after the failures of a [`retry`] round: one second after the first, doubled with
/// each further failure up to five minutes, with no limit on the number of attempts.
const RETRIES: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(5 * 60))
    .without_max_times();

/// Runs `round` until it succeeds or fails permanently. A transient failure
/// ([`Transient::is_transient`]) is written to standard error after `what`, and the round runs
/// again after a delay that starts at one second and doubles with each failure, up to five
/// minutes, with no limit on the number of attempts.
///
/// # Errors
///
/// Returns the first failure of `round` that is not transient.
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

/// Returns the setting `name`, parsed as a `T`.
///
/// # Errors
///
/// Returns [`Error::Unset`] if the component has no such setting, and the errors of
/// [`optional_setting`].
pub fn setting<T>(name: &str) -> Result<T>
where
    T: FromStr,
    T::Err: StdError + Send + Sync + 'static,
{
    optional_setting(name)?.ok_or_else(|| Error::Unset(name.to_owned()))
}

/// Returns the setting `name`, parsed as a `T`, or `None` if the component has no such setting.
///
/// # Errors
///
/// Returns [`Error::Setting`] if the setting does not parse as a `T`, and [`Error::Config`] if
/// `wasi:config` fails to read it.
pub fn optional_setting<T>(name: &str) -> Result<Option<T>>
where
    T: FromStr,
    T::Err: StdError + Send + Sync + 'static,
{
    let value = config::store::get(name).map_err(Error::Config)?;
    let parse = |value: String| {
        value.parse().map_err(|error| Error::Setting {
            name: name.to_owned(),
            source: Box::new(error),
        })
    };
    value.map(parse).transpose()
}

/// A program to run, and how ([`Process::start`]).
#[derive(Debug, Clone)]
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

impl Command {
    /// Returns a command that runs `program` with `arguments`, in the kernel's directory and
    /// environment.
    pub fn new(
        program: impl Into<String>,
        arguments: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Command {
            program: program.into(),
            arguments: arguments.into_iter().map(Into::into).collect(),
            environment: Vec::new(),
            directory: None,
        }
    }
}

/// The number of bytes of a program's standard error that [`Process::wait`] keeps, the last it
/// writes, from which a failure reports its last lines ([`tail`]).
const KEPT: usize = 64 * 1024;

/// A program on the host, started through `locket:kernel/programs`: its standard error, and how it
/// ended. [`Process::start`] returns its standard output beside it.
pub struct Process {
    /// The program.
    pub program: String,
    /// The standard error.
    pub stderr: StreamReader<u8>,
    /// How the program ended, available once it ends.
    pub status: FutureReader<Exit>,
}

impl fmt::Debug for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Process")
            .field("program", &self.program)
            .finish_non_exhaustive()
    }
}

impl Process {
    /// Starts `command` with `stdin` as its standard input, or with its standard input closed
    /// where `stdin` is `None`, and returns the process and its standard output.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Request`] if the program does not start, as `locket:kernel/programs`
    /// answers: `retry` if it cannot start now.
    pub async fn start(
        command: Command,
        stdin: Option<StreamReader<u8>>,
    ) -> Result<(Process, StreamReader<u8>)> {
        let stdin = stdin.unwrap_or_else(|| {
            let (input, stdin) = wit_stream::new::<u8>();
            drop(input);
            stdin
        });
        let Command {
            program,
            arguments,
            environment,
            directory,
        } = command;
        let command = programs::Command {
            arguments,
            environment,
            directory,
        };
        let (stdout, stderr, status) = programs::run(program.clone(), command, stdin).await?;
        let process = Process {
            program,
            stderr,
            status,
        };
        Ok((process, stdout))
    }

    /// Runs `command` with its standard input closed until it exits, and returns its standard
    /// output, as [`std::process::Command::output`] does.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Process::start`] and [`Process::wait`].
    pub async fn output(command: Command) -> Result<Vec<u8>> {
        let (process, stdout) = Process::start(command, None).await?;
        let (stdout, waited) = futures::join!(stdout.collect(), process.wait());
        waited?;
        Ok(stdout)
    }

    /// Waits for the program to exit, reading its standard error and keeping the last of it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exited`], with the last lines of standard error ([`tail`]), if the
    /// program does not exit with status 0.
    pub async fn wait(self) -> Result<()> {
        let Process {
            program,
            mut stderr,
            status,
        } = self;
        let mut kept = VecDeque::with_capacity(KEPT);
        loop {
            let (result, chunk) = stderr.read(Vec::with_capacity(KEPT)).await;
            kept.extend(chunk);
            kept.drain(..kept.len().saturating_sub(KEPT));
            if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                break;
            }
        }
        let status = status.await;
        if status.success() {
            return Ok(());
        }
        let output = tail(String::from_utf8_lossy(kept.make_contiguous()).lines());
        Err(Error::Exited(Exited {
            program,
            status,
            output,
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use wit_parser::{InterfaceId, Resolve, Type, TypeDefKind, TypeId};

    /// Returns the resolved WIT root, `wit/`.
    fn resolved() -> Resolve {
        let wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("wit");
        let mut resolve = Resolve::default();
        resolve.push_dir(&wit).expect("the WIT resolves");
        resolve
    }

    /// Returns each interface of each of locket's packages in `resolve` that a request carries
    /// between components: each but `locket:kernel/apps`, which the kernel serves to the
    /// components of its own host, and which passes `wasi:http`'s resources and errors.
    fn interfaces(resolve: &Resolve) -> impl Iterator<Item = InterfaceId> {
        let packages = resolve.packages.iter().map(|(_, package)| package);
        let locket = packages.filter(|package| package.name.namespace == "locket");
        let interfaces = locket.flat_map(|package| package.interfaces.values().copied());
        let apps = schema::interface::kernel::APPS;
        interfaces.filter(move |interface| resolve.id_of(*interface).as_deref() != Some(&*apps))
    }

    /// Returns the type that `id` refers to, following each `use` of it.
    fn defined(resolve: &Resolve, mut id: TypeId) -> TypeId {
        while let TypeDefKind::Type(Type::Id(used)) = resolve.types[id].kind {
            id = used;
        }
        id
    }

    #[test]
    fn every_function_of_locket_returns_a_component_error() {
        let resolve = &resolved();
        let types = interfaces(resolve).find(|interface| {
            resolve.id_of(*interface).as_deref() == Some(schema::interface::kernel::TYPES.as_str())
        });
        let error = resolve.interfaces[types.expect("locket:kernel/types")].types["error"];
        let returns_error = |result: Option<Type>| {
            let Some(Type::Id(result)) = result else {
                return false;
            };
            let TypeDefKind::Result(result) = &resolve.types[result].kind else {
                return false;
            };
            matches!(result.err, Some(Type::Id(err)) if defined(resolve, err) == error)
        };
        let mut others = Vec::new();
        for interface in interfaces(resolve) {
            for function in resolve.interfaces[interface].functions.values() {
                if !returns_error(function.result) {
                    others.push((resolve.id_of(interface), function.name.clone()));
                }
            }
        }
        assert_eq!(others, []);
    }

    #[test]
    fn the_wit_error_is_schemas_error() {
        fn same(error: crate::types::Error) -> schema::Error {
            error
        }
        let error = schema::Error::Reject("refused".into());
        assert_eq!(same(error.clone()), error);
    }

    #[test]
    fn no_interface_between_components_passes_a_resource() {
        let resolve = &resolved();
        let mut resources = Vec::new();
        for interface in interfaces(resolve) {
            for (name, id) in &resolve.interfaces[interface].types {
                if matches!(
                    resolve.types[defined(resolve, *id)].kind,
                    TypeDefKind::Resource
                ) {
                    resources.push((resolve.id_of(interface), name.clone()));
                }
            }
        }
        assert_eq!(resources, []);
    }

    #[test]
    fn every_handle_is_send_so_a_routers_handler_holds_it_across_an_await() {
        use super::{Contents, Declarations, Process, Subscription, Topic, Writer};
        use schema::declaration::Envelope;

        fn send<T: Send>() {}
        send::<Topic<Envelope>>();
        send::<Subscription<Envelope>>();
        send::<Contents>();
        send::<Writer>();
        send::<Process>();
        send::<Declarations>();
    }
}
