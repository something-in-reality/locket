//! The library that locket components are written against.
//!
//! A component is defined by its world: the interfaces it imports and exports, as typed WIT in
//! the style of WASI 0.3. Locket's own packages are under `wit/`: `locket:component` (the `error`
//! that any request may return), `locket:proc`, `locket:identity`, the provider packages
//! `locket:machine`, `locket:dns` and `locket:bucket`, and `locket:database`, which `database`
//! serves. The types that a component signs, logs or sends are defined in [`schema`], which this
//! crate re-exports.
//!
//! [`database`], [`proc`], [`identity`], [`component`] and [`config`] are the wit-bindgen bindings
//! of `locket:database`, `locket:proc`, `locket:identity`, `locket:component` and `wasi:config`. A
//! component's own bindings refer to them with wit-bindgen's `with` option, so its exports use
//! their types.
//!
//! [`setting`] reads and parses a setting from `wasi:config`. [`declarations`] subscribes to the
//! declarations signed by the locket's key: the latest, then each newer one; [`declaration`]
//! returns the latest declaration returned by any subscription of the component.
//!
//! [`Database`] is `locket:database`, the database's operations ([`schema::database::Database`]).
//! On top of it, a [`Topic`] is a topic of one [`Event`](schema::Event) type: its events are
//! appended, and read as a [`Subscription`], which yields the current state of the topic followed
//! by its changes, and which a [`Table`](schema::database::Table) folds to the newest event of each
//! key; [`Followed`] is a subscription together with its table. A component that acts on a topic
//! subscribes to it from its `wasi:cli/run`. Each event is stored as its postcard encoding, and
//! may carry a body of any size, whose bytes are [`Contents`], written through a [`Writer`].
//!
//! A [`Process`] is a program on the host, started through `locket:proc`.
//!
//! [`retry`] runs a round of a component's work again after each transient failure, with
//! `backon`'s exponential backoff on `wasi:clocks` ([`sleep`]).
//!
//! [`filesystem`] accesses the directories that the component has grants for. With the feature
//! `sockets`, [`tcp`] provides TCP through `wasi:sockets`: a listener, and a connection that
//! implements tokio's `AsyncRead` and `AsyncWrite`. With the feature `http`, [`http`] sends
//! requests through `wasi:http/client`.
//!
//! The bindings compile on every target but call the host only on WebAssembly, so a component's
//! logic and glue code can be checked and unit-tested natively.

use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable as _};
use futures::StreamExt as _;

use wit_bindgen::{FutureReader, JoinHandle, StreamReader};

pub use schema;
use schema::database::{Item, Start};
use schema::declaration::{Declaration, Signed};
use schema::identity::{Id, Locket};
use schema::nix::Exited;
use schema::{Error, Result};

#[allow(
    missing_docs,
    missing_debug_implementations,
    reason = "wit-bindgen generates the items and documents what the WIT documents"
)]
mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:guest;

            world guest {
                import locket:database/database@1.0.0;
                import locket:proc/proc@1.0.0;
                import locket:identity/identity@1.0.0;
                import wasi:config/store@0.2.0-rc.1;
            }
        "#,
        path: [
            "wit/component.wit",
            "wit/deps/clocks.wit",
            "wit/database.wit",
            "wit/proc.wit",
            "wit/identity.wit",
            "wit/deps/config",
        ],
        with: { "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock },
        generate_all,
    });
}

pub use bindings::locket::{component, database, identity, proc};
pub use bindings::wasi::config;

pub mod filesystem;
#[cfg(feature = "http")]
pub mod http;
#[cfg(feature = "sockets")]
pub mod tcp;
mod topic;

pub use topic::{Contents, Database, End, Followed, Items, Subscription, Topic, Writer};

use bindings::wit_stream;

/// The delay after the first failure of a [`retry`] round. It doubles with each further failure,
/// up to [`LONGEST`].
const FIRST: Duration = Duration::from_secs(1);

/// The maximum delay after a failure of a [`retry`] round.
const LONGEST: Duration = Duration::from_secs(5 * 60);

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
    let backoff = ExponentialBuilder::new()
        .with_min_delay(FIRST)
        .with_max_delay(LONGEST)
        .without_max_times();
    round
        .retry(backoff)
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

/// Subscribes to the declarations signed by the locket's key, starting from the latest one in
/// `locket:declaration`. The key is the one whose id is the setting
/// [`LOCKET_ID`](schema::setting::LOCKET_ID).
///
/// # Errors
///
/// Returns the errors of [`setting`] and of [`Topic::subscribe`].
pub async fn declarations() -> Result<Declarations> {
    Ok(Declarations {
        locket: setting(schema::setting::LOCKET_ID)?,
        signed: Topic::new().subscribe(Start::Newest).await?,
        serial: None,
    })
}

/// The latest declaration returned by any [`Declarations`] of the component. This is a static
/// and not a thread local, because each component-model task, `run` and each request, has its
/// own thread locals.
static NEWEST: Mutex<Option<Arc<Declaration>>> = Mutex::new(None);

/// Returns the latest declaration returned by any [`Declarations`] of the component, which each
/// of its exports uses to respond, or `None` if none has been returned yet.
pub fn declaration() -> Option<Arc<Declaration>> {
    NEWEST
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// A subscription to the declarations signed by the locket's key, returned by [`declarations`].
#[derive(Debug)]
pub struct Declarations {
    locket: Id<Locket>,
    signed: Subscription<Signed>,
    /// The serial of the last returned declaration.
    serial: Option<u64>,
}

impl Declarations {
    /// Returns the next declaration, once the topic has one. The first is the latest in the
    /// topic, and each one after that supersedes the previous one. An event that the locket's key
    /// did not sign is skipped. A returned declaration becomes the value of [`declaration`] if it
    /// supersedes the one stored there. Cancel safe, like a [`Subscription`].
    ///
    /// # Errors
    ///
    /// Returns the error that ends the subscription.
    pub async fn next(&mut self) -> Result<Declaration> {
        loop {
            let item = self.signed.next().await;
            let Item::Event(event) =
                item.unwrap_or_else(|| Err(schema::database::Error::Ended.into()))?
            else {
                continue;
            };
            let signed = event.decode::<Signed>().ok().and_then(|event| event.value);
            let opened = signed.and_then(|signed| signed.open(&self.locket).ok());
            if let Some(declaration) = opened.filter(|opened| opened.supersedes(self.serial)) {
                self.serial = Some(declaration.serial);
                let mut newest = NEWEST.lock().unwrap_or_else(PoisonError::into_inner);
                if declaration.supersedes(newest.as_ref().map(|newest| newest.serial)) {
                    *newest = Some(Arc::new(declaration.clone()));
                }
                return Ok(declaration);
            }
        }
    }
}

/// The maximum number of standard error lines in an [`Exited`].
const STDERR_LINES: usize = 20;

impl proc::proc::Command {
    /// Returns a command that runs `program` with `arguments`, in the kernel's directory and
    /// environment.
    pub fn new(program: impl Into<String>, arguments: impl IntoIterator<Item = String>) -> Self {
        proc::proc::Command {
            program: program.into(),
            arguments: arguments.into_iter().collect(),
            environment: Vec::new(),
            directory: None,
        }
    }
}

/// A program on the host, started through `locket:proc`: its standard output, its standard
/// error, and its exit status, which is 128 plus the signal number if a signal terminated it.
pub struct Process {
    /// The program.
    pub program: String,
    /// The standard output.
    pub stdout: StreamReader<u8>,
    /// The standard error.
    pub stderr: StreamReader<u8>,
    /// The exit status, available once the program exits.
    pub status: FutureReader<i32>,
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
    pub async fn start(command: proc::proc::Command) -> Result<Process> {
        let (input, stdin) = wit_stream::new::<u8>();
        drop(input);
        Process::fed(command, stdin).await
    }

    /// Starts `command` with `stdin` as its standard input.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if the component's grant does not name the program, and
    /// [`Error::Retry`] if the program cannot start now.
    pub async fn fed(command: proc::proc::Command, stdin: StreamReader<u8>) -> Result<Process> {
        let program = command.program.clone();
        let (stdout, stderr, status) = proc::proc::run(command, stdin).await?;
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
    /// Returns [`Exited`], with the last lines of standard error, if the program exits with a
    /// nonzero status.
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
        if status == 0 {
            return Ok(stdout);
        }
        let stderr = String::from_utf8_lossy(&stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        let output = lines[lines.len().saturating_sub(STDERR_LINES)..].join("\n");
        Err(Exited {
            program,
            status,
            output,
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

impl From<component::types::Error> for Error {
    fn from(error: component::types::Error) -> Error {
        match error {
            component::types::Error::Retry(message) => Error::Retry(message),
            component::types::Error::Reject(message) => Error::Reject(message),
        }
    }
}

impl From<Error> for component::types::Error {
    fn from(error: Error) -> component::types::Error {
        match error {
            Error::Retry(message) => component::types::Error::Retry(message),
            Error::Reject(message) => component::types::Error::Reject(message),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use wit_parser::{InterfaceId, Resolve, Type, TypeDefKind, TypeId, UnresolvedPackageGroup};

    /// Returns the resolved WIT under `wit/`: each package, and the WASI packages under
    /// `wit/deps/`.
    fn resolved() -> Resolve {
        let wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("wit");
        let mut groups = Vec::new();
        for directory in [wit.clone(), wit.join("deps")] {
            for entry in std::fs::read_dir(directory)
                .expect("the WIT reads")
                .flatten()
            {
                let path = entry.path();
                if path.is_dir() && entry.file_name() != "deps" {
                    groups.push(UnresolvedPackageGroup::parse_dir(&path).expect("a package"));
                } else if path.is_file() {
                    let text = std::fs::read_to_string(&path).expect("a file of WIT");
                    let group = UnresolvedPackageGroup::parse(&path, &text);
                    groups.push(group.map_err(|(_, error)| error).expect("a package"));
                }
            }
        }
        let main = groups.pop().expect("a package");
        let mut resolve = Resolve::default();
        resolve.push_groups(main, groups).expect("the WIT resolves");
        resolve
    }

    /// Returns each interface of each of locket's packages in `resolve`.
    fn interfaces(resolve: &Resolve) -> impl Iterator<Item = InterfaceId> {
        let packages = resolve.packages.iter().map(|(_, package)| package);
        let locket = packages.filter(|package| package.name.namespace == "locket");
        locket.flat_map(|package| package.interfaces.values().copied())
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
            resolve.id_of(*interface).as_deref() == Some("locket:component/types@1.0.0")
        });
        let error = resolve.interfaces[types.expect("locket:component/types")].types["error"];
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
        use schema::declaration::Signed;

        fn send<T: Send>() {}
        send::<Topic<Signed>>();
        send::<Subscription<Signed>>();
        send::<Contents>();
        send::<Writer>();
        send::<Process>();
    }
}
