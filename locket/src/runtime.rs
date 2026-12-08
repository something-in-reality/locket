//! A component's side of its kernel: the bindings every component shares, `proc`, `config` and
//! the bindings of [`blob`](crate::blob), and what [`component!`](crate::component) expands to.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;

use crate::{
    Client, Error, Event, Import, Interface, Package, Placement, Principal, Record, decode, log,
};

/// The bindings of `locket:plug/types`, `locket:proc/proc`, `locket:blob/store` and
/// `wasi:config/store`.
#[allow(missing_docs, reason = "wit-bindgen documents what the WIT documents")]
pub(crate) mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:runtime;

            package wasi:config@0.2.0-rc.1 {
                interface store {
                    variant error { upstream(string), io(string) }
                    get: func(key: string) -> result<option<string>, error>;
                    get-all: func() -> result<list<tuple<string, string>>, error>;
                }
            }

            world imports {
                import locket:plug/types@1.0.0;
                import locket:proc/proc@1.0.0;
                import locket:blob/store@1.0.0;
                import wasi:config/store@0.2.0-rc.1;
            }
        "#,
        path: ["wit/plug.wit", "wit/proc.wit", "wit/blob.wit"],
        generate_all,
        generate_unused_types: true,
    });
}

/// `locket:plug/types`, as wit-bindgen generates it: the module a component's bindings use for
/// [`Principal`] and [`Error`].
pub mod types {
    pub use super::bindings::locket::plug::types::*;
}

/// Generates a component's bindings with wit-bindgen.
///
/// The bindings are expanded by this crate's macro, so the `unsafe` code wit-bindgen writes is
/// code of an external macro in the component's crate.
#[doc(hidden)]
#[macro_export]
macro_rules! __generate {
    ($($input:tt)*) => {
        $crate::__private::wit_bindgen::generate!($($input)*);
    };
}

pub mod proc {
    //! `locket:proc`: runs a program of the host, where the declaration grants the component it.
    //!
    //! A component calls [`run`] where its world imports `locket:proc/proc@1.0.0`.

    pub use wit_bindgen::{FutureReader, StreamReader, StreamResult, StreamWriter};

    pub use super::bindings::locket::proc::proc::Command;
    use super::bindings::{locket::proc::proc, wit_stream};
    use crate::Result;

    /// A program running on the host.
    #[derive(Debug)]
    pub struct Child {
        /// Its standard output.
        pub stdout: StreamReader<u8>,
        /// Its standard error.
        pub stderr: StreamReader<u8>,
        /// Its exit status, which is 128 and the signal's number where a signal ended it.
        pub status: FutureReader<i32>,
    }

    /// Returns a stream and the writer that feeds it: a program's standard input.
    pub fn stdin() -> (StreamWriter<u8>, StreamReader<u8>) {
        wit_stream::new()
    }

    /// Runs `command` on the host, fed `stdin`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`](crate::Error::Reject) where the component is not granted the
    /// program, or the host has none of its name.
    pub async fn run(command: Command, stdin: StreamReader<u8>) -> Result<Child> {
        let (stdout, stderr, status) = proc::run(command, stdin).await?;
        Ok(Child {
            stdout,
            stderr,
            status,
        })
    }
}

pub mod config {
    //! `wasi:config/store`: the component's settings, as the declaration states them, and the
    //! ones the kernel sets beside them, named in [`setting`](crate::setting).
    //!
    //! A component calls [`get`] where its world imports `wasi:config/store@0.2.0-rc.1`.

    use super::bindings::wasi::config::store;
    use crate::{Error, Result};

    /// Returns the setting `name`, or `None` where the component has none of that name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] where the kernel cannot read the component's settings.
    pub fn get(name: &str) -> Result<Option<String>> {
        store::get(name).map_err(|error| match error {
            store::Error::Upstream(message) | store::Error::Io(message) => Error::Retry(message),
        })
    }
}

impl From<types::Principal> for Principal {
    fn from(principal: types::Principal) -> Principal {
        match principal {
            types::Principal::Component(types::Placement { component, host }) => {
                Principal::Component(Placement { component, host })
            }
            types::Principal::Person(address) => Principal::Person(address),
            types::Principal::Anonymous => Principal::Anonymous,
        }
    }
}

impl From<Principal> for types::Principal {
    fn from(principal: Principal) -> types::Principal {
        match principal {
            Principal::Component(Placement { component, host }) => {
                types::Principal::Component(types::Placement { component, host })
            }
            Principal::Person(address) => types::Principal::Person(address),
            Principal::Anonymous => types::Principal::Anonymous,
        }
    }
}

impl From<types::Import> for Import {
    fn from(import: types::Import) -> Import {
        let interface = match import.interface {
            types::Interface::Client => Interface::Client,
            types::Interface::Producer => Interface::Producer,
            types::Interface::Reader => Interface::Reader,
            types::Interface::Consumer => Interface::Consumer,
        };
        Import {
            package: import.package,
            interface,
        }
    }
}

impl From<types::Error> for Error {
    fn from(error: types::Error) -> Error {
        match error {
            types::Error::Retry(message) => Error::Retry(message),
            types::Error::Reject(message) => Error::Reject(message),
        }
    }
}

impl From<Error> for types::Error {
    fn from(error: Error) -> types::Error {
        match error {
            Error::Retry(message) => types::Error::Retry(message),
            Error::Reject(message) => types::Error::Reject(message),
        }
    }
}

/// Returns whether `a` and `b` are equal, in a constant.
pub(crate) const fn str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// A function a package's `handler` is routed to, of one of two forms:
///
/// | Form | Takes |
/// |---|---|
/// | `async fn(Principal, P) -> Result<Vec<u8>>` | The request decoded as the package's wire type `P` |
/// | `async fn(Principal, Import, Vec<u8>) -> Result<Vec<u8>>` | The import and the request's bytes |
///
/// `T` is the form's arguments.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a function a package's `handler` is routed to",
    label = "routed to a `handler`",
    note = "a handler is `async fn(Principal, P) -> locket::Result<Vec<u8>>`, where `P` is a \
            `locket::Package`, or `async fn(Principal, Import, Vec<u8>) -> locket::Result<Vec<u8>>`"
)]
pub trait Handler<T> {
    /// The package whose wire type the function takes; `None` for the form over bytes.
    const PACKAGE: Option<&'static str>;

    /// Calls the function with a request from `principal` sent on `import`.
    fn call(
        self,
        principal: Principal,
        import: Import,
        request: Vec<u8>,
    ) -> impl Future<Output = crate::Result<Vec<u8>>>;
}

impl<F, Fut, P> Handler<(Principal, P)> for F
where
    F: FnOnce(Principal, P) -> Fut,
    Fut: Future<Output = crate::Result<Vec<u8>>>,
    P: Package,
{
    const PACKAGE: Option<&'static str> = Some(P::NAME);

    async fn call(
        self,
        principal: Principal,
        _: Import,
        request: Vec<u8>,
    ) -> crate::Result<Vec<u8>> {
        self(principal, decode(&request)?).await
    }
}

impl<F, Fut> Handler<(Principal, Import, Vec<u8>)> for F
where
    F: FnOnce(Principal, Import, Vec<u8>) -> Fut,
    Fut: Future<Output = crate::Result<Vec<u8>>>,
{
    const PACKAGE: Option<&'static str> = None;

    fn call(
        self,
        principal: Principal,
        import: Import,
        request: Vec<u8>,
    ) -> impl Future<Output = crate::Result<Vec<u8>>> {
        self(principal, import, request)
    }
}

/// Fails to evaluate where the function `f`, routed to the `handler` of `package`, takes the wire
/// type of another package.
pub const fn handled<T, F: Handler<T>>(_: &F, package: &str) {
    if let Some(name) = F::PACKAGE {
        assert!(
            str_eq(name, package),
            "the function routed to a package's `handler` takes the wire type of another package"
        );
    }
}

/// Fails to evaluate where the function `f`, routed to the `consumer` of `topic`, takes an event
/// of another topic.
pub const fn consumed<E, F, Fut>(_: &F, topic: &str)
where
    E: Event,
    F: Fn(Record<E>) -> Fut,
{
    assert!(
        str_eq(E::TOPIC, topic),
        "the function routed to a topic's `consumer` takes an event of another topic"
    );
}

/// Handles a request from `principal`, sent on `import`, with `f`.
pub async fn handle<T, F: Handler<T>>(
    principal: types::Principal,
    import: types::Import,
    request: Vec<u8>,
    f: F,
) -> Result<Vec<u8>, types::Error> {
    f.call(principal.into(), import.into(), request)
        .await
        .map_err(types::Error::from)
}

/// Returns the error of a send on an import the world does not have.
pub fn unimported(package: &str, interface: Interface) -> Error {
    Error::Reject(format!("the world does not import `{package}/{interface}`"))
}

/// Runs a component's consumers beside `routed`, the function routed to `wasi:cli/run`.
///
/// Returns where `routed` fails, or where it succeeds and the component has no consumer.
#[expect(clippy::result_unit_err, reason = "the result of `wasi:cli/run`")]
pub async fn run(
    consumers: Vec<Pin<Box<dyn Future<Output = Infallible>>>>,
    routed: impl Future<Output = Result<(), ()>>,
) -> Result<(), ()> {
    let consumers = async {
        futures::future::join_all(consumers).await;
        Ok(())
    };
    futures::future::try_join(consumers, routed)
        .await
        .map(|((), ())| ())
}

/// Returns the consumer of `E`'s topic that hands each event to `f`, as [`consume`] does.
pub fn consumer<E, C, F, Fut>(client: &'static C, f: F) -> Pin<Box<dyn Future<Output = Infallible>>>
where
    E: Event + 'static,
    C: Client,
    F: Fn(Record<E>) -> Fut + 'static,
    Fut: Future<Output = crate::Result<()>> + 'static,
{
    Box::pin(consume(client, f))
}

/// The most events a consumer takes in one poll.
const POLL: u32 = 64;

/// The wait after a first poll or commit that failed, in nanoseconds; it doubles with each
/// failure after.
const BACKOFF: u64 = 100_000_000;

/// The longest wait after a poll or commit that failed, in nanoseconds.
const BACKOFF_CAP: u64 = 10_000_000_000;

/// Takes the events of `E`'s topic for the component's consumer, hands each to `f` in the order
/// of their offsets, and commits each with `f`'s result; an event that does not decode as `E` is
/// committed rejected. An event retried ends the poll's events, so the next poll takes it again
/// before any after it, and so does a commit `log` rejects, which another replica's lease
/// causes. A poll or commit that failed to reach `log` is sent again after a backoff.
async fn consume<E, C, F, Fut>(client: &C, f: F) -> Infallible
where
    E: Event,
    C: Client,
    F: Fn(Record<E>) -> Fut,
    Fut: Future<Output = crate::Result<()>>,
{
    const {
        assert!(
            crate::imports(C::IMPORTS, E::TOPIC, Interface::Consumer),
            "the world does not import the `consumer` of the event's topic"
        )
    };
    let mut failed = 0;
    loop {
        let poll = log::Poll { limit: POLL };
        let records = match crate::exchange(client, E::TOPIC, Interface::Consumer, poll).await {
            Ok(records) => records,
            Err(_) => {
                failed += 1;
                sleep(backoff(failed)).await;
                continue;
            }
        };
        failed = 0;
        for record in records {
            let offset = record.offset;
            let result = match record.decode::<E>() {
                Ok(record) => f(record).await,
                Err(error) => Err(error),
            };
            let retried = matches!(result, Err(Error::Retry(_)));
            let committed = loop {
                match client.commit::<E>(offset, result.clone()).await {
                    Ok(()) => break true,
                    Err(Error::Reject(_)) => break false,
                    Err(Error::Retry(_)) => {
                        failed += 1;
                        sleep(backoff(failed)).await;
                    }
                }
            };
            failed = 0;
            if retried || !committed {
                break;
            }
        }
    }
}

/// Returns the wait after `failures` failures in a row, in nanoseconds.
fn backoff(failures: u32) -> u64 {
    let doublings = failures.saturating_sub(1).min(32);
    BACKOFF.saturating_mul(1 << doublings).min(BACKOFF_CAP)
}

/// Waits `nanoseconds`.
#[cfg(target_arch = "wasm32")]
async fn sleep(nanoseconds: u64) {
    wasip3::clocks::monotonic_clock::wait_for(nanoseconds).await;
}

/// Waits `nanoseconds`, blocking the thread: natively, a component runs only in its tests.
#[cfg(not(target_arch = "wasm32"))]
async fn sleep(nanoseconds: u64) {
    std::thread::sleep(std::time::Duration::from_nanos(nanoseconds));
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use futures::FutureExt as _;
    use postcard_schema::Schema;
    use serde::{Deserialize, Serialize};

    use super::*;
    use crate::encode;

    #[derive(Debug, PartialEq, Serialize, Deserialize, Schema)]
    struct Note(String);

    impl Event for Note {
        const TOPIC: &'static str = "test:notes@1";
        type Key = String;

        fn key(&self) -> String {
            self.0.clone()
        }
    }

    /// A consumer's log: answers each poll with the next of `polls`, then never; records each
    /// commit.
    #[derive(Default)]
    struct Log {
        polls: RefCell<VecDeque<crate::Result<Vec<log::Record>>>>,
        commits: RefCell<Vec<(u64, crate::Result<()>)>>,
    }

    impl Client for Log {
        fn send_bytes(
            &self,
            package: &str,
            interface: Interface,
            request: Vec<u8>,
        ) -> impl Future<Output = crate::Result<Vec<u8>>> {
            assert_eq!((package, interface), (Note::TOPIC, Interface::Consumer));
            let response = match decode(&request).expect("a request of a consumer") {
                log::Consumer::Poll(_) => {
                    let polled = self.polls.borrow_mut().pop_front();
                    polled.map(|records| records.map(|records| encode(&records)))
                }
                log::Consumer::Commit(log::Commit { offset, result }) => {
                    self.commits.borrow_mut().push((offset, result));
                    Some(Ok(encode(&())))
                }
            };
            async move {
                match response {
                    None => std::future::pending().await,
                    Some(response) => response,
                }
            }
        }
    }

    fn record(offset: u64, value: Vec<u8>) -> log::Record {
        log::Record {
            offset,
            time: 0,
            author: Principal::Anonymous,
            key: encode("a"),
            value: Some(value),
            blobs: Vec::new(),
        }
    }

    // A consumer polls again after a failure and after an empty poll, hands each event to its
    // function in order, and commits each with its result: an undecodable event rejected.
    #[test]
    fn a_consumer_commits_each_event_with_its_result() {
        let log = Log::default();
        log.polls.borrow_mut().extend([
            Err(Error::Retry("restarting".into())),
            Ok(Vec::new()),
            Ok(vec![
                record(3, encode(&Note("a".into()))),
                record(5, vec![0xff]),
            ]),
        ]);
        let handled = RefCell::new(Vec::new());
        let consume = consume(&log, |record: Record<Note>| {
            handled.borrow_mut().push(record.offset);
            async { Err(Error::Reject("refused".into())) }
        });
        assert!(consume.now_or_never().is_none());
        assert_eq!(*handled.borrow(), [3]);
        let commits = log.commits.borrow();
        assert_eq!(commits[0], (3, Err(Error::Reject("refused".into()))));
        assert_eq!(commits[1].0, 5);
        assert!(
            matches!(&commits[1].1, Err(Error::Reject(reason)) if reason.starts_with("undecodable"))
        );
    }

    // An event retried ends its poll's events: the next poll takes it again before the rest.
    #[test]
    fn a_retried_event_is_taken_again_before_the_next() {
        let log = Log::default();
        let batch = || {
            vec![
                record(3, encode(&Note("a".into()))),
                record(4, encode(&Note("b".into()))),
            ]
        };
        log.polls.borrow_mut().extend([Ok(batch()), Ok(batch())]);
        let handled = RefCell::new(Vec::new());
        let consume = consume(&log, |record: Record<Note>| {
            handled.borrow_mut().push(record.offset);
            let first = handled.borrow().len() == 1;
            async move {
                if first {
                    Err(Error::Retry("busy".into()))
                } else {
                    Ok(())
                }
            }
        });
        assert!(consume.now_or_never().is_none());
        assert_eq!(*handled.borrow(), [3, 3, 4]);
        let committed: Vec<u64> = log
            .commits
            .borrow()
            .iter()
            .map(|(offset, _)| *offset)
            .collect();
        assert_eq!(committed, [3, 3, 4]);
    }

    // A handler takes the request as its package's wire type, or the import and the bytes.
    #[test]
    fn a_handler_takes_its_wire_type_or_the_bytes() {
        use crate::mail::Message;

        async fn typed(_: Principal, message: Message) -> crate::Result<Vec<u8>> {
            assert_eq!(message.subject, "code");
            Ok(crate::respond::<Message>(&()))
        }
        async fn bytes(_: Principal, import: Import, request: Vec<u8>) -> crate::Result<Vec<u8>> {
            assert_eq!(import.interface, Interface::Reader);
            Ok(request)
        }
        const _: () = handled(&typed, "locket:mail@1");
        const _: () = handled(&bytes, "test:notes@1");

        let import = |interface| types::Import {
            package: "locket:mail@1".into(),
            interface,
        };
        let message = Message {
            from: "a@example.org".into(),
            to: vec!["b@example.org".into()],
            subject: "code".into(),
            text: String::new(),
            html: None,
        };
        let handled = handle(
            types::Principal::Anonymous,
            import(types::Interface::Client),
            encode(&message),
            typed,
        );
        assert!(matches!(handled.now_or_never(), Some(Ok(response)) if response == encode(&())));
        let handled = handle(
            types::Principal::Anonymous,
            import(types::Interface::Reader),
            vec![1],
            bytes,
        );
        assert!(matches!(handled.now_or_never(), Some(Ok(response)) if response == [1]));
        let handled = handle(
            types::Principal::Anonymous,
            import(types::Interface::Client),
            vec![],
            typed,
        );
        assert!(matches!(
            handled.now_or_never(),
            Some(Err(types::Error::Reject(_)))
        ));
    }

    #[test]
    fn backoff_doubles_to_its_cap() {
        assert_eq!(backoff(1), BACKOFF);
        assert_eq!(backoff(2), 2 * BACKOFF);
        assert_eq!(backoff(7), 64 * BACKOFF);
        assert_eq!(backoff(8), BACKOFF_CAP);
        assert_eq!(backoff(u32::MAX), BACKOFF_CAP);
    }
}
