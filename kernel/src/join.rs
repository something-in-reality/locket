//! The traits the native components state, implemented over the runtime, the log and the
//! network, and each native component as the runtime runs it.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use runtime::{Handler, Importer, Message, Native, State};
use schema::log::{Event, Offset, Put};
use schema::native::{BLOB, LOG, SSH};
use schema::ssh::Open;
use schema::{Hash, Name, Principal, Topic};
use wasmtime::component::{Accessor, Instance};

/// The runtime, as `log` reaches the log of another kernel: a request from `log` to `log`.
pub(crate) struct Peers(pub(crate) runtime::Kernel);

impl log::Peers for Peers {
    async fn request(&self, host: &str, request: Vec<u8>) -> io::Result<Vec<u8>> {
        let host: Name = host.parse().map_err(io::Error::other)?;
        let log = Name::from_static(LOG);
        let request = schema::log::Request(request);
        let answer = self.0.request(&log, Some(&host), &log, request).await;
        Ok(answer.map_err(io::Error::other)?.value)
    }
}

/// The runtime, as `log` reaches the instances of its kernel: each export called with `log`'s
/// own bindings.
pub(crate) struct Instances(pub(crate) runtime::Kernel);

impl log::Instances for Instances {
    fn tell(&self, watcher: &Name, event: Event) -> BoxFuture<'static, schema::Result<()>> {
        let (kernel, watcher) = (self.0.clone(), watcher.clone());
        Box::pin(async move {
            kernel
                .export(&watcher, move |accessor, instance| {
                    told(accessor, instance, event)
                })
                .await
        })
    }

    fn hand(
        &self,
        consumer: &Name,
        event: Event,
    ) -> BoxFuture<'static, schema::Result<Result<(), String>>> {
        let (kernel, consumer) = (self.0.clone(), consumer.clone());
        Box::pin(async move {
            kernel
                .export(&consumer, move |accessor, instance| {
                    handed(accessor, instance, event)
                })
                .await
        })
    }
}

/// Tells the watcher `instance` `event`, as [`log::tell`] does.
fn told(
    accessor: &Accessor<State>,
    instance: Instance,
    event: Event,
) -> BoxFuture<'_, wasmtime::Result<()>> {
    Box::pin(log::tell(accessor, instance, State::table, event))
}

/// Hands the consumer `instance` `event`, as [`log::hand`] does.
fn handed(
    accessor: &Accessor<State>,
    instance: Instance,
    event: Event,
) -> BoxFuture<'_, wasmtime::Result<Result<(), String>>> {
    Box::pin(log::hand(accessor, instance, State::table, event))
}

/// The log, as `blob` reads and appends a container's events.
pub(crate) struct Topics(pub(crate) log::Component);

impl blob::Log for Topics {
    fn get(
        &self,
        author: &Principal,
        topic: &Topic,
        key: &str,
    ) -> BoxFuture<'static, schema::Result<Option<Event>>> {
        let (log, topic, key) = (self.0.log(author.clone()), topic.clone(), key.to_owned());
        Box::pin(async move { Ok(log.get(&topic, &key).await?) })
    }

    fn keys(
        &self,
        author: &Principal,
        topic: &Topic,
        after: Option<&str>,
        limit: usize,
    ) -> BoxFuture<'static, schema::Result<Vec<String>>> {
        let (log, topic) = (self.0.log(author.clone()), topic.clone());
        let after = after.map(str::to_owned);
        Box::pin(async move { Ok(log.keys(&topic, after.as_deref(), limit).await?) })
    }

    fn range(
        &self,
        author: &Principal,
        topic: &Topic,
        from: Offset,
        limit: usize,
    ) -> BoxFuture<'static, schema::Result<Vec<Event>>> {
        let (log, topic) = (self.0.log(author.clone()), topic.clone());
        Box::pin(async move { Ok(log.range(&topic, from, limit).await?) })
    }

    fn next(
        &self,
        author: &Principal,
        topic: &Topic,
        from: Offset,
    ) -> BoxFuture<'static, schema::Result<Event>> {
        let (log, topic) = (self.0.log(author.clone()), topic.clone());
        Box::pin(async move { Ok(log.next(&topic, from).await?) })
    }

    fn append(&self, author: &Principal, puts: Vec<Put>) -> BoxFuture<'static, schema::Result<()>> {
        let log = self.0.log(author.clone());
        Box::pin(async move { Ok(log.append(puts).await.map(drop)?) })
    }
}

/// The runtime's clock, as `blob` holds by it.
pub(crate) struct Clock(pub(crate) Arc<dyn runtime::Clock>);

impl blob::Clock for Clock {
    fn now(&self) -> Duration {
        self.0.now()
    }
}

/// The runtime's programs, as `ssh` runs sshd.
pub(crate) struct Programs(pub(crate) Arc<dyn runtime::Proc>);

impl ssh::Spawn for Programs {
    fn spawn(&self, program: &Path, arguments: &[String]) -> io::Result<ssh::Child> {
        let command = runtime::Command {
            program: program.display().to_string(),
            arguments: arguments.to_vec(),
            environment: Vec::new(),
            directory: None,
        };
        let process = self.0.spawn(command)?;
        Ok(ssh::Child {
            stdin: process.stdin,
            stdout: process.stdout,
            stderr: process.stderr,
            status: process.status,
        })
    }
}

/// `log` as the runtime runs it: its interfaces linked into an importer, and its requests
/// between kernels handled.
pub(crate) struct LogNative(pub(crate) log::Component);

impl Native for LogNative {
    const NAME: &'static str = LOG;

    fn link(&self, importer: &mut Importer<'_>) -> wasmtime::Result<()> {
        let grants = importer.component.grants.topics.clone();
        importer.slot(self.0.context(importer.principal.clone(), grants));
        log::add_to_linker(importer.linker, |state: &mut State| {
            let (table, context) = state.slot::<log::Context>();
            log::View::new(table, context)
        })
    }
}

impl Handler for LogNative {
    type Request = schema::log::Request;

    fn handle(
        &self,
        principal: Principal,
        request: Message<schema::log::Request>,
    ) -> BoxFuture<'static, schema::Result<Message<Vec<u8>>>> {
        let log = self.0.clone();
        Box::pin(async move {
            let schema::log::Request(request) = request.value;
            Ok(Message::from(log.handle(&principal, request).await?))
        })
    }
}

/// `blob` as the runtime runs it: `locket:blobstore` linked into an importer, and the store the
/// runtime reads components from.
#[derive(Clone)]
pub(crate) struct BlobNative(pub(crate) blob::Component);

impl Native for BlobNative {
    const NAME: &'static str = BLOB;

    fn link(&self, importer: &mut Importer<'_>) -> wasmtime::Result<()> {
        let containers = importer.component.grants.containers.clone();
        importer.slot(self.0.context(importer.principal.clone(), containers));
        blob::add_to_linker(importer.linker, |state: &mut State| {
            let (table, context) = state.slot::<blob::Context>();
            blob::View::new(table, context)
        })
    }
}

impl runtime::Store for BlobNative {
    fn read(&self, hash: Hash) -> BoxFuture<'static, schema::Result<Bytes>> {
        let blob = self.0.clone();
        Box::pin(async move { Ok(blob.read(hash).await?) })
    }
}

/// `ssh` as the runtime runs it: each [`Open`] answered with a session.
pub(crate) struct SshNative(pub(crate) ssh::Server);

impl Native for SshNative {
    const NAME: &'static str = SSH;
}

impl Handler for SshNative {
    type Request = Open;

    fn handle(
        &self,
        principal: Principal,
        request: Message<Open>,
    ) -> BoxFuture<'static, schema::Result<Message<()>>> {
        let opened = match request.streams.into_iter().next() {
            Some(input) => self.0.open(&principal, input),
            None => Err(schema::Error::Reject("a session carries a stream".into())),
        };
        Box::pin(async move {
            Ok(Message {
                value: (),
                streams: vec![opened?],
            })
        })
    }
}
