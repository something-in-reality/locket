//! Exports `test:probe/probe`: each function uses one import of the world and answers what the
//! import answered, its error as the import's own type. Exports `locket:keyvalue/watcher`, which
//! keeps each change it is told in the instance's memory, for `watched`.

use std::net::SocketAddr;
use std::sync::Mutex;

use bindings::{exports, locket, wasi, wit_future, wit_stream};
use exports::locket::keyvalue::watcher;
use exports::test::probe::probe::{Guest, Told, Unswapped};
use locket::blobstore::blobstore;
use locket::blobstore::types::ObjectId;
use locket::component::types::Error;
use locket::identity::identity;
use locket::keyvalue::atomics::{self, Cas, CasError};
use locket::keyvalue::store::{self, Bucket, KeyResponse};
use locket::proc::proc::{self, Command};
use wasi::clocks::system_clock::{self, Instant};
use wasi::config::store as config;
use wasi::filesystem::preopens;
use wasi::filesystem::types::{
    DescriptorFlags, ErrorCode as FilesystemError, OpenFlags, PathFlags,
};
use wasi::http::types::{ErrorCode as HttpError, Fields, Method, Request, Scheme};
use wasi::sockets::types::{
    ErrorCode as SocketError, IpAddressFamily, IpSocketAddress, Ipv4SocketAddress,
    Ipv6SocketAddress, TcpSocket,
};
use wit_bindgen::{StreamReader, StreamResult};

/// The world's bindings, in a module of their own: the package `locket` they name is not the
/// crate `locket`.
mod bindings {
    wit_bindgen::generate!({ path: "wit", world: "test:probe/guest", generate_all });
}

/// The bytes one read asks for.
const CHUNK: usize = 64 * 1024;

/// What the watcher was told, in order.
static TOLD: Mutex<Vec<Told>> = Mutex::new(Vec::new());

struct Probe;

bindings::export!(Probe with_types_in bindings);

/// Returns `text`, an IP address and a port, as `wasi:sockets` takes it.
fn address(text: &str) -> Result<IpSocketAddress, Error> {
    let address: SocketAddr = text
        .parse()
        .map_err(|_| Error::Reject(format!("`{text}` is no address")))?;
    Ok(match address {
        SocketAddr::V4(address) => {
            let [a, b, c, d] = address.ip().octets();
            IpSocketAddress::Ipv4(Ipv4SocketAddress {
                port: address.port(),
                address: (a, b, c, d),
            })
        }
        SocketAddr::V6(address) => {
            let [a, b, c, d, e, f, g, h] = address.ip().segments();
            IpSocketAddress::Ipv6(Ipv6SocketAddress {
                port: address.port(),
                flow_info: address.flowinfo(),
                address: (a, b, c, d, e, f, g, h),
                scope_id: address.scope_id(),
            })
        }
    })
}

/// Returns a new TCP socket of the family of `address`.
fn socket(address: &IpSocketAddress) -> Result<TcpSocket, SocketError> {
    let family = match address {
        IpSocketAddress::Ipv4(_) => IpAddressFamily::Ipv4,
        IpSocketAddress::Ipv6(_) => IpAddressFamily::Ipv6,
    };
    TcpSocket::create(family)
}

/// Returns every byte of `stream`, read to its end.
async fn drain(mut stream: StreamReader<u8>) -> Vec<u8> {
    let mut read = Vec::new();
    loop {
        let (result, chunk) = stream.read(Vec::with_capacity(CHUNK)).await;
        read.extend(chunk);
        if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
            return read;
        }
    }
}

/// Returns the bucket `topic`.
async fn bucket(topic: String) -> Result<Bucket, store::Error> {
    store::open(topic).await
}

/// Returns the end of an object's value whose future was dropped unwritten.
fn unfinished() -> Result<(), String> {
    Err("the value is unfinished".to_owned())
}

/// Writes `content` as the object `id`: its stream ends, and its future is `ok` where `finished`
/// and dropped unwritten otherwise.
async fn write_object(id: ObjectId, content: Vec<u8>, finished: bool) -> Result<(), String> {
    let container = blobstore::get_container(id.container).await?;
    let (mut stream, value) = wit_stream::new::<u8>();
    let (end, ended) = wit_future::new::<Result<(), String>>(unfinished);
    let write = async move {
        stream.write_all(content).await;
        drop(stream);
        if finished {
            drop(end.write(Ok(())).await);
        } else {
            drop(end);
        }
    };
    let (written, ()) = futures::join!(container.write_data(id.object, (value, ended)), write);
    written
}

impl Guest for Probe {
    async fn now() -> Result<Instant, Error> {
        Ok(system_clock::now())
    }

    async fn random(length: u64) -> Result<Vec<u8>, Error> {
        Ok(wasi::random::random::get_random_bytes(length))
    }

    async fn arguments() -> Result<Vec<String>, Error> {
        Ok(wasi::cli::environment::get_arguments())
    }

    async fn allocate(size: u64) -> Result<(), Error> {
        let size = usize::try_from(size).map_err(|_| Error::Reject("too large".to_owned()))?;
        let mut held = vec![0_u8; size];
        for (at, byte) in held.iter_mut().enumerate() {
            *byte = at as u8;
        }
        std::hint::black_box(&held);
        Ok(())
    }

    async fn directories() -> Result<Vec<String>, Error> {
        let directories = preopens::get_directories().into_iter();
        Ok(directories.map(|(_, path)| path).collect())
    }

    async fn write(path: String, contents: Vec<u8>) -> Result<Result<(), FilesystemError>, Error> {
        let directories = preopens::get_directories().into_iter();
        let under = directories.filter_map(|(directory, base)| {
            let below = path.strip_prefix(base.trim_end_matches('/'))?;
            let below = below.strip_prefix('/')?.to_owned();
            Some((base.len(), directory, below))
        });
        let Some((_, directory, below)) = under.max_by_key(|(length, _, _)| *length) else {
            return Ok(Err(FilesystemError::NoEntry));
        };
        let opened = directory
            .open_at(
                PathFlags::empty(),
                below,
                OpenFlags::CREATE | OpenFlags::TRUNCATE,
                DescriptorFlags::WRITE,
            )
            .await;
        let file = match opened {
            Ok(file) => file,
            Err(error) => return Ok(Err(error)),
        };
        let (mut stream, data) = wit_stream::new::<u8>();
        let written = file.write_via_stream(data, 0);
        stream.write_all(contents).await;
        drop(stream);
        Ok(written.await)
    }

    async fn fetch(url: String) -> Result<Result<u16, HttpError>, Error> {
        let unparsed = || Error::Reject(format!("`{url}` is no URL"));
        let (scheme, rest) = url.split_once("://").ok_or_else(unparsed)?;
        let (authority, path) = match rest.find('/') {
            Some(at) => rest.split_at(at),
            None => (rest, "/"),
        };
        let scheme = match scheme {
            "https" => Scheme::Https,
            "http" => Scheme::Http,
            other => Scheme::Other(other.to_owned()),
        };
        let (trailers, ended) = wit_future::new(|| Ok(None));
        drop(trailers);
        let (request, _sent) = Request::new(Fields::new(), None, ended, None);
        let stated = [
            request.set_method(&Method::Get),
            request.set_scheme(Some(&scheme)),
            request.set_authority(Some(authority)),
            request.set_path_with_query(Some(path)),
        ];
        if stated.iter().any(Result::is_err) {
            return Err(unparsed());
        }
        let sent = wasi::http::client::send(request).await;
        Ok(sent.map(|response| response.get_status_code()))
    }

    async fn bind(address: String) -> Result<Result<(), SocketError>, Error> {
        let address = self::address(&address)?;
        Ok(socket(&address).and_then(|socket| socket.bind(address)))
    }

    async fn connect(address: String) -> Result<Result<(), SocketError>, Error> {
        let address = self::address(&address)?;
        Ok(match socket(&address) {
            Ok(socket) => socket.connect(address).await,
            Err(error) => Err(error),
        })
    }

    async fn settings() -> Result<Result<Vec<(String, String)>, config::Error>, Error> {
        Ok(config::get_all())
    }

    async fn key(name: String) -> Result<String, Error> {
        identity::key(name).await
    }

    async fn token(audience: String) -> Result<String, Error> {
        identity::token(audience).await
    }

    async fn sign(name: String, data: Vec<u8>) -> Result<Vec<u8>, Error> {
        identity::sign(name, data).await
    }

    async fn run(program: String, arguments: Vec<String>) -> Result<i32, Error> {
        let command = Command {
            program,
            arguments,
            environment: Vec::new(),
            directory: None,
        };
        let (input, stdin) = wit_stream::new::<u8>();
        drop(input);
        let (stdout, stderr, status) = proc::run(command, stdin).await?;
        futures::join!(drain(stdout), drain(stderr));
        Ok(status.await)
    }

    async fn get(
        topic: String,
        key: String,
    ) -> Result<Result<Option<Vec<u8>>, store::Error>, Error> {
        Ok(match bucket(topic).await {
            Ok(bucket) => bucket.get(key).await,
            Err(error) => Err(error),
        })
    }

    async fn set(
        topic: String,
        key: String,
        value: Vec<u8>,
    ) -> Result<Result<(), store::Error>, Error> {
        Ok(match bucket(topic).await {
            Ok(bucket) => bucket.set(key, value).await,
            Err(error) => Err(error),
        })
    }

    async fn delete(topic: String, key: String) -> Result<Result<(), store::Error>, Error> {
        Ok(match bucket(topic).await {
            Ok(bucket) => bucket.delete(key).await,
            Err(error) => Err(error),
        })
    }

    async fn keys(
        topic: String,
        cursor: Option<String>,
    ) -> Result<Result<KeyResponse, store::Error>, Error> {
        Ok(match bucket(topic).await {
            Ok(bucket) => bucket.list_keys(cursor).await,
            Err(error) => Err(error),
        })
    }

    async fn increment(
        topic: String,
        key: String,
        delta: i64,
    ) -> Result<Result<i64, store::Error>, Error> {
        Ok(match bucket(topic).await {
            Ok(bucket) => atomics::increment(&bucket, key, delta).await,
            Err(error) => Err(error),
        })
    }

    async fn swap(
        topic: String,
        key: String,
        value: Vec<u8>,
        between: Option<Vec<u8>>,
    ) -> Result<Result<(), Unswapped>, Error> {
        let swapped = async {
            let bucket = bucket(topic).await.map_err(Unswapped::StoreError)?;
            let cas = Cas::new(&bucket, key.clone()).await;
            let cas = cas.map_err(Unswapped::StoreError)?;
            if let Some(between) = between {
                bucket
                    .set(key, between)
                    .await
                    .map_err(Unswapped::StoreError)?;
            }
            match atomics::swap(cas, value).await {
                Ok(()) => Ok(()),
                Err(CasError::StoreError(error)) => Err(Unswapped::StoreError(error)),
                Err(CasError::CasFailed(cas)) => {
                    let current = cas.current().await.map_err(Unswapped::StoreError)?;
                    Err(Unswapped::CasFailed(current))
                }
            }
        };
        Ok(swapped.await)
    }

    async fn watched() -> Result<Vec<Told>, Error> {
        let told = TOLD
            .lock()
            .map_err(|_| Error::Retry("poisoned".to_owned()))?;
        Ok(told.clone())
    }

    async fn fold(offset: u64) -> Result<Vec<(String, u64, Vec<u8>)>, Error> {
        use ::locket::schema::certificate::Certificate;
        use ::locket::schema::log::{Start, Table};
        use ::locket::schema::{self, Error as Refusal};
        use ::locket::topic::Topic;

        let refused = |error| match error {
            Refusal::Retry(reason) => Error::Retry(reason),
            Refusal::Reject(reason) => Error::Reject(reason),
        };
        let certificates = Topic::<Certificate>::new();
        let mut newest = certificates.subscribe(Start::Newest).await.map_err(refused)?;
        let mut table = Table::default();
        let reached = newest.reach(&mut table, offset.into()).await;
        reached.map_err(refused)?;
        let rows = table.iter().map(|(key, event)| {
            let value = event.value.as_ref().map(schema::encode);
            (key.to_owned(), event.offset.into(), value.unwrap_or_default())
        });
        Ok(rows.collect())
    }

    async fn write_object(
        id: ObjectId,
        content: Vec<u8>,
        finished: bool,
    ) -> Result<Result<(), String>, Error> {
        Ok(write_object(id, content, finished).await)
    }

    async fn read_object(
        id: ObjectId,
        start: u64,
        end: u64,
        replacement: Option<Vec<u8>>,
    ) -> Result<Result<Vec<u8>, String>, Error> {
        let read = async {
            let container = blobstore::get_container(id.container.clone()).await?;
            let (stream, ended) = container.get_data(id.object.clone(), start, end).await?;
            if let Some(replacement) = replacement {
                write_object(id, replacement, true).await?;
            }
            let bytes = drain(stream).await;
            ended.await?;
            Ok(bytes)
        };
        Ok(read.await)
    }

    async fn copy_object(
        source: ObjectId,
        destination: ObjectId,
    ) -> Result<Result<(), String>, Error> {
        Ok(blobstore::copy_object(source, destination).await)
    }

    async fn move_object(
        source: ObjectId,
        destination: ObjectId,
    ) -> Result<Result<(), String>, Error> {
        Ok(blobstore::move_object(source, destination).await)
    }

    async fn delete_object(id: ObjectId) -> Result<Result<(), String>, Error> {
        let deleted = async {
            let container = blobstore::get_container(id.container).await?;
            container.delete_object(id.object).await
        };
        Ok(deleted.await)
    }
}

impl watcher::Guest for Probe {
    async fn on_set(_: Bucket, key: String, value: Vec<u8>) {
        TOLD.lock()
            .expect("one thread")
            .push(Told::Set((key, value)));
    }

    async fn on_delete(_: Bucket, key: String) {
        TOLD.lock().expect("one thread").push(Told::Delete(key));
    }
}
