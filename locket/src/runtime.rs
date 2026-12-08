//! A component's side of its kernel: the bindings every component shares, `proc` and `config`,
//! and what [`component!`](crate::component) expands to.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;

use crate::{Client, Error, Event, Interface, Placement, Principal, Record, Request, decode, encode, log};

/// The bindings of `locket:plug/types`, `locket:proc/proc` and `wasi:config/store`.
#[allow(missing_docs, reason = "wit-bindgen documents what the WIT documents")]
mod bindings {
    wit_bindgen::generate!({
        inline: r#"
            package locket:component;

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
                import wasi:config/store@0.2.0-rc.1;
            }
        "#,
        path: ["wit/plug.wit", "wit/proc.wit"],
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
        Ok(Child { stdout, stderr, status })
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
            types::Principal::Host(host) => Principal::Host(host),
            types::Principal::Operator => Principal::Operator,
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
            Principal::Host(host) => types::Principal::Host(host),
            Principal::Operator => types::Principal::Operator,
            Principal::Person(address) => types::Principal::Person(address),
            Principal::Anonymous => types::Principal::Anonymous,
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

/// Fails to evaluate where the function `f`, routed to the `handler` of `package`, takes a
/// request of another package.
pub const fn handled<R, F, Fut>(_: &F, package: &str)
where
    R: Request,
    F: FnOnce(Principal, R) -> Fut,
{
    assert!(
        str_eq(R::PACKAGE, package),
        "the function routed to a package's `handler` takes a request of another package"
    );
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

/// Handles `request` from `principal` with `f`: decodes the request and encodes its response.
pub async fn handle<R, F, Fut>(
    principal: types::Principal,
    request: Vec<u8>,
    f: F,
) -> Result<Vec<u8>, types::Error>
where
    R: Request,
    F: FnOnce(Principal, R) -> Fut,
    Fut: Future<Output = crate::Result<R::Response>>,
{
    let response = match decode(&request) {
        Ok(request) => f(principal.into(), request).await,
        Err(error) => Err(error),
    };
    response.map(|response| encode(&response)).map_err(types::Error::from)
}

/// Returns the error of a send on an import the world does not have.
pub fn unimported(package: &str, interface: Interface) -> Error {
    Error::Reject(format!("the world does not import `{package}/{interface}`"))
}

/// Runs a component's consumers beside `routed`, the function routed to `wasi:cli/run`.
///
/// Returns where `routed` fails, or where it succeeds and the component has no consumer.
pub async fn run(
    consumers: Vec<Pin<Box<dyn Future<Output = Infallible>>>>,
    routed: impl Future<Output = Result<(), ()>>,
) -> Result<(), ()> {
    let consumers = async {
        futures::future::join_all(consumers).await;
        Ok(())
    };
    futures::future::try_join(consumers, routed).await.map(|((), ())| ())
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

/// The wait after a first failed poll or commit, in nanoseconds; it doubles with each failure
/// after.
const BACKOFF: u64 = 100_000_000;

/// The longest wait after a failed poll or commit, in nanoseconds.
const BACKOFF_CAP: u64 = 10_000_000_000;

/// Takes the events of `E`'s topic for the component's consumer group, hands each to `f` in the
/// order of their offsets, and commits each with `f`'s result; an event that does not decode as
/// `E` is committed rejected. A failed poll or commit is sent again after a backoff.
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
    let mut failures = 0;
    loop {
        let request = log::Request::Poll { topic: E::TOPIC.into(), limit: POLL };
        let polled = match client.log(E::TOPIC, Interface::Consumer, &request).await {
            Ok(log::Response::Records(records)) => Ok(records),
            Ok(other) => Err(log::unexpected(&other)),
            Err(error) => Err(error),
        };
        let Ok(records) = polled else {
            failures += 1;
            sleep(backoff(failures)).await;
            continue;
        };
        failures = 0;
        for record in records {
            let offset = record.offset;
            let result = match record.decode::<E>() {
                Ok(record) => f(record).await,
                Err(error) => Err(error),
            };
            let mut failed = 0;
            while client.commit::<E>(offset, result.clone()).await.is_err() {
                failed += 1;
                sleep(backoff(failed)).await;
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
            let response = match decode(&request).expect("a log request") {
                log::Request::Poll { .. } => {
                    let polled = self.polls.borrow_mut().pop_front();
                    polled.map(|records| records.map(|records| encode(&log::Response::Records(records))))
                }
                log::Request::Commit { offset, result, .. } => {
                    self.commits.borrow_mut().push((offset, result));
                    Some(Ok(encode(&log::Response::Committed)))
                }
                other => panic!("unexpected {other:?}"),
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
            author: Principal::Operator,
            key: encode("a"),
            value: Some(value),
            blobs: Vec::new(),
        }
    }

    // A consumer polls again after a failure, hands each event to its function in order, and
    // commits each with its result: an undecodable event rejected.
    #[test]
    fn a_consumer_commits_each_event_with_its_result() {
        let log = Log::default();
        log.polls.borrow_mut().extend([
            Err(Error::Retry("restarting".into())),
            Ok(vec![record(3, encode(&Note("a".into()))), record(5, vec![0xff])]),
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
        assert!(matches!(&commits[1].1, Err(Error::Reject(reason)) if reason.starts_with("undecodable")));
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
