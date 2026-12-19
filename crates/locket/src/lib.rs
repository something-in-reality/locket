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
//! [`database`], [`proc`], [`identity`], [`types`] and [`config`] are the wit-bindgen bindings
//! of `locket:database/database`, `locket:kernel/proc`, `locket:kernel/identity`,
//! `locket:kernel/types` and `wasi:config/store`. A component's own bindings refer to them with
//! wit-bindgen's `with` option, so its exports use their types.
//!
//! [`setting`] reads and parses a setting from `wasi:config`. [`declarations`] follows the
//! declarations that the host's kernel stores, signed by the locket's key, through
//! `locket:kernel/host`: the newest, then each newer one; [`declaration`] returns the newest
//! declaration returned to the component.
//!
//! [`Database`] is `locket:database`, the database's operations ([`schema::database::Database`]).
//! On top of it, a [`Topic`] is a topic of one [`Event`](schema::Event) type: its events are
//! appended, and read as a [`Subscription`], which yields the current state of the topic followed
//! by its changes, and which a [`Table`](schema::database::Table) folds to the newest event of each
//! key; [`Followed`] is a subscription together with its table. A component that acts on a topic
//! subscribes to it from its `wasi:cli/run`. Each event is stored as its postcard encoding, and
//! may carry a body of any size, whose bytes are [`Contents`], written through a [`Writer`].
//!
//! A [`Process`] is a program on the host, started through `locket:kernel/proc`.
//!
//! [`retry`] runs a round of a component's work again after each transient failure, with
//! `backon`'s exponential backoff on `wasi:clocks` ([`sleep`]).
//!
//! [`filesystem`] opens a directory below the component's preopened directories: `/state`, with
//! the grant `state`, and `/`, with the grant `unsafe`.
//!
//! The bindings compile on every target but call the host only on WebAssembly, so a component's
//! logic and glue code can be checked and unit-tested natively.

use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};

use wit_bindgen::{FutureReader, JoinHandle, StreamReader};

pub use schema;
use schema::declaration::{Declaration, Envelope, System};
use schema::identity::{Id, Locket};
use schema::kernel::Exit;
use schema::nix::Exited;
use schema::{Error, Result};

#[expect(
    missing_docs,
    reason = "wit-bindgen generates the items and documents what the WIT documents"
)]
mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:guest;

            world guest {
                import locket:database/database@2.0.0;
                import locket:kernel/proc@3.0.0;
                import locket:kernel/identity@3.0.0;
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

pub use bindings::locket::database::database;
pub use bindings::locket::kernel::{host, identity, proc};

/// `locket:kernel/types`, which a component's bindings take with wit-bindgen's `with`: its `error`
/// is [`Error`] itself, so an export returns a [`Result`] and `?` converts what it calls, and its
/// `exit` is [`schema::kernel::Exit`].
pub mod types {
    pub use crate::bindings::locket::kernel::types::*;
    pub use schema::Error;
    pub use schema::kernel::Exit;
}
pub use bindings::wasi::config;

pub mod filesystem;
mod topic;

pub use topic::{Contents, Database, End, Followed, Items, Subscription, Topic, Writer};

use bindings::wit_stream;

/// The delays after the failures of a [`retry`] round: one second after the first, doubled with
/// each further failure up to five minutes, with no limit on the number of attempts.
const RETRIES: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(5 * 60))
    .without_max_times();

/// Runs `round` until it succeeds or fails permanently. A failure for which `transient` returns
/// `true` is written to standard error after `what`, and the round runs again after a delay that
/// starts at one second and doubles with each failure, up to five minutes, with no limit on the
/// number of attempts.
///
/// # Errors
///
/// Returns the first failure of `round` for which `transient` returns `false`.
pub async fn retry<T, E, F, Fut>(
    what: &str,
    transient: impl FnMut(&E) -> bool,
    round: F,
) -> std::result::Result<T, E>
where
    E: std::error::Error + 'static,
    F: FnMut() -> Fut,
    Fut: Future<Output = std::result::Result<T, E>>,
{
    round
        .retry(RETRIES)
        .sleep(sleep)
        .when(transient)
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
/// Returns [`Error::Reject`] if the component has no such setting or it does not parse as a
/// `T`, and [`Error::Retry`] if `wasi:config` cannot respond now.
pub fn setting<T>(name: &str) -> Result<T>
where
    T: FromStr,
    T::Err: fmt::Display,
{
    optional_setting(name)?.ok_or_else(|| Error::Reject(format!("no setting `{name}`")))
}

/// Returns the setting `name`, parsed as a `T`, or `None` if the component has no such setting.
///
/// # Errors
///
/// Returns [`Error::Reject`] if the setting does not parse as a `T`, and [`Error::Retry`] if
/// `wasi:config` cannot respond now.
pub fn optional_setting<T>(name: &str) -> Result<Option<T>>
where
    T: FromStr,
    T::Err: fmt::Display,
{
    let value = config::store::get(name)?;
    let parse = |value: String| {
        value
            .parse()
            .map_err(|error| Error::Reject(format!("invalid setting `{name}`: {error}")))
    };
    value.map(parse).transpose()
}

/// Follows the declarations that the host's kernel stores and the locket's key signed, starting
/// from the newest. The key is the one whose id is the setting
/// [`LOCKET_ID`](schema::setting::LOCKET_ID).
///
/// # Errors
///
/// Returns the errors of [`setting`].
pub fn declarations() -> Result<Declarations> {
    Ok(Declarations {
        locket: setting(schema::setting::LOCKET_ID)?,
        serial: None,
    })
}

/// The newest declarations returned by any [`Declarations`] of the component. This is a static
/// and not a thread local, because each component-model task, `run` and each request, has its
/// own thread locals.
static NEWEST: Mutex<Option<Arc<Declared>>> = Mutex::new(None);

/// Returns the newest declarations returned by any [`Declarations`] of the component, which each
/// of its exports uses to respond, or `None` if none have been returned yet.
pub fn declared() -> Option<Arc<Declared>> {
    NEWEST
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Returns the newest declaration whose format the component reads, of those returned by any
/// [`Declarations`] of the component, or `None` if none has been returned yet.
pub fn declaration() -> Option<Arc<Declaration>> {
    declared().map(|declared| declared.declaration.clone())
}

/// The declarations of the component's host, as [`Declarations::next`] returns them: the newest
/// envelope the host's kernel stores, and the newest declaration the component reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declared {
    /// The envelope of the newest declaration. Its serial is above the declaration's where its
    /// format is one this version does not read.
    pub envelope: Envelope,
    /// The newest declaration whose format this version reads: the one the kernel applies.
    pub declaration: Arc<Declaration>,
}

impl Declared {
    /// Returns whether the newest declaration is of a format this version does not read, so
    /// that only its envelope is known.
    pub fn unread(&self) -> bool {
        self.envelope.serial != self.declaration.serial
    }
}

/// The declarations that the host's kernel stores, as [`declarations`] follows them.
#[derive(Debug)]
pub struct Declarations {
    locket: Id<Locket>,
    /// The serial of the last returned envelope.
    serial: Option<u64>,
}

impl Declarations {
    /// Returns the declarations once the kernel stores one that the locket's key signed whose
    /// serial is above the last returned one, and that or an older one has a format this
    /// version reads. They become the value of [`declared`] if they are newer than the ones
    /// stored there. Each time the kernel answers with nothing to return, it is asked again for
    /// a serial above the newest it stores. Cancel safe.
    ///
    /// # Errors
    ///
    /// Returns the kernel's error, which is `retry` while it cannot answer.
    pub async fn next(&mut self) -> Result<Arc<Declared>> {
        let mut after = self.serial;
        loop {
            let kept = host::declared(after).await?;
            let stored = kept.iter().map(|(envelope, _)| envelope.serial).max();
            after = stored.or(after);
            let kept = kept.into_iter().filter_map(|(envelope, body)| {
                let envelope = Envelope::try_from(envelope).ok()?;
                envelope.verify(&self.locket).ok()?;
                Some((envelope, body))
            });
            let mut newest = None;
            let mut read = None;
            for (envelope, body) in kept {
                if let Ok(declaration) = envelope.open(&body, &self.locket) {
                    read = Some(declaration);
                }
                newest = Some(envelope);
            }
            let (Some(envelope), Some(declaration)) = (newest, read) else {
                continue;
            };
            if self.serial.is_some_and(|serial| envelope.serial <= serial) {
                continue;
            }
            self.serial = Some(envelope.serial);
            let declared = Arc::new(Declared {
                envelope,
                declaration: Arc::new(declaration),
            });
            let mut stored = NEWEST.lock().unwrap_or_else(PoisonError::into_inner);
            let serial = stored.as_ref().map(|stored| stored.envelope.serial);
            if serial.is_none_or(|serial| declared.envelope.serial > serial) {
                *stored = Some(declared.clone());
            }
            return Ok(declared);
        }
    }
}

impl TryFrom<host::Envelope> for Envelope {
    type Error = schema::ParseError;

    /// Returns the envelope `locket:kernel/host` carries, with each host's name and each store
    /// path parsed.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`](schema::ParseError) for a name or a store path that does not
    /// parse.
    fn try_from(envelope: host::Envelope) -> std::result::Result<Envelope, schema::ParseError> {
        let systems = envelope.systems.into_iter().map(|(host, system)| {
            let system = System {
                path: system.path.parse()?,
                derivation: system.derivation.parse()?,
            };
            let name = host.parse();
            let name =
                name.map_err(|error| schema::ParseError::new("name", &host).with_source(error));
            Ok((name?, system))
        });
        Ok(Envelope {
            serial: envelope.serial,
            systems: systems.collect::<std::result::Result<_, schema::ParseError>>()?,
            format: envelope.format,
            digest: envelope.digest,
            signature: envelope.signature,
        })
    }
}

/// The number of lines of a program's output that a failure reports ([`tail`]).
pub const LINES: usize = 25;

/// Returns the last [`LINES`] of `lines` that are not blank, in order, one per line.
pub fn tail<'a>(lines: impl IntoIterator<Item = &'a str>) -> String {
    let lines = lines.into_iter().filter(|line| !line.trim().is_empty());
    let lines: Vec<&str> = lines.collect();
    lines[lines.len().saturating_sub(LINES)..].join("\n")
}

impl proc::Command {
    /// Returns a command that runs `program` with `arguments`, in the kernel's directory and
    /// environment.
    pub fn new(
        program: impl Into<String>,
        arguments: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        proc::Command {
            program: program.into(),
            arguments: arguments.into_iter().map(Into::into).collect(),
            environment: Vec::new(),
            directory: None,
        }
    }
}

/// A program on the host, started through `locket:kernel/proc`: its standard output, its standard
/// error, and how it ended.
pub struct Process {
    /// The program.
    pub program: String,
    /// The standard output.
    pub stdout: StreamReader<u8>,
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
    /// Starts `command` with its standard input closed.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Process::fed`].
    pub async fn start(command: proc::Command) -> Result<Process> {
        let (input, stdin) = wit_stream::new::<u8>();
        drop(input);
        Process::fed(command, stdin).await
    }

    /// Starts `command` with `stdin` as its standard input.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if the program does not start, and [`Error::Retry`] if it cannot
    /// start now.
    pub async fn fed(command: proc::Command, stdin: StreamReader<u8>) -> Result<Process> {
        let program = command.program.clone();
        let (stdout, stderr, status) = proc::run(command, stdin).await?;
        Ok(Process {
            program,
            stdout,
            stderr,
            status,
        })
    }

    /// Waits for the program to exit, and returns its standard output.
    ///
    /// # Errors
    ///
    /// Returns [`Exited`], with the last lines of standard error ([`tail`]), if the program does
    /// not exit with status 0.
    pub async fn output(self) -> std::result::Result<Vec<u8>, Exited> {
        let Process {
            program,
            stdout,
            stderr,
            status,
        } = self;
        let stderr: JoinHandle<Vec<u8>> = wit_bindgen::spawn_local(stderr.collect());
        let stdout = stdout.collect().await;
        let stderr = stderr.await.unwrap_or_default();
        let status = status.await;
        if status.success() {
            return Ok(stdout);
        }
        Err(Exited {
            program,
            status,
            output: tail(String::from_utf8_lossy(&stderr).lines()),
        })
    }
}

impl From<config::store::Error> for Error {
    /// Returns a failure of `wasi:config` as [`Error::Retry`], so the request may be sent again.
    fn from(error: config::store::Error) -> Error {
        match error {
            config::store::Error::Upstream(message) | config::store::Error::Io(message) => {
                Error::Retry(message)
            }
        }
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
        let apps = Some(schema::interface::kernel::APPS);
        interfaces.filter(move |interface| resolve.id_of(*interface).as_deref() != apps)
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
            resolve.id_of(*interface).as_deref() == Some(schema::interface::kernel::TYPES)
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
        use super::{Contents, Process, Subscription, Topic, Writer};
        use schema::declaration::Envelope;

        fn send<T: Send>() {}
        send::<Topic<Envelope>>();
        send::<Subscription<Envelope>>();
        send::<Contents>();
        send::<Writer>();
        send::<Process>();
    }
}
