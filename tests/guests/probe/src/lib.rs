//! Exports `test:probe/probe`. Each function calls one import of the world and returns the
//! import's result, with the error in the import's own type.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use ::locket::types::Error;
use bindings::{exports, locket, wasi, wit_future, wit_stream};
use exports::test::probe::probe::{Body, Guest};
use locket::database::database;
use locket::kernel::identity;
use wasi::clocks::system_clock::{self, Instant};
use wasi::config::store as config;
use wasi::filesystem::preopens;
use wasi::filesystem::types::{
    Descriptor, DescriptorFlags, ErrorCode as FilesystemError, OpenFlags, PathFlags,
};
use wasi::http::types::{ErrorCode as HttpError, Fields, Method, Request, Scheme};
use wasi::sockets::ip_name_lookup::{self, ErrorCode as LookupError};
use wasi::sockets::types::{
    ErrorCode as SocketError, IpAddress, IpAddressFamily, IpSocketAddress, Ipv4SocketAddress,
    Ipv6SocketAddress, TcpSocket,
};
use wit_bindgen::{StreamReader, StreamResult};

/// The world's bindings and the exports of [`Probe`], in a separate module because the package
/// `locket` they reference is not the crate `locket`.
#[expect(
    unsafe_code,
    reason = "wit-bindgen generates the canonical ABI's unsafe glue"
)]
mod bindings {
    use super::Probe;

    wit_bindgen::generate!({
        path: ["../../../crates/locket/wit", "wit"],
        world: "test:probe/guest",
        with: { "locket:kernel/types@3.0.0": ::locket::types },
        generate_all,
    });

    export!(Probe);
}

/// The number of bytes each read requests.
const CHUNK: usize = 64 * 1024;

/// The probe, which [`bindings`] exports.
struct Probe;

/// Parses `text`, an IP address and a port, into the form `wasi:sockets` takes.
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

/// Formats `address`, in the form `wasi:sockets` returns, as text.
fn text(address: IpAddress) -> String {
    match address {
        IpAddress::Ipv4((a, b, c, d)) => Ipv4Addr::new(a, b, c, d).to_string(),
        IpAddress::Ipv6((a, b, c, d, e, f, g, h)) => {
            Ipv6Addr::new(a, b, c, d, e, f, g, h).to_string()
        }
    }
}

/// Returns a new TCP socket in the address family of `address`.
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

/// Returns the preopened directory whose path is the longest that `path` begins with, and the
/// rest of `path` below it, or `None` where no preopened directory contains `path`.
fn below(path: &str) -> Option<(Descriptor, String)> {
    let directories = preopens::get_directories().into_iter();
    let under = directories.filter_map(|(directory, base)| {
        let below = path.strip_prefix(base.trim_end_matches('/'))?;
        let below = below.strip_prefix('/')?.to_owned();
        Some((base.len(), directory, below))
    });
    let (_, directory, below) = under.max_by_key(|(length, _, _)| *length)?;
    Some((directory, below))
}

/// Returns the end of a body whose future was dropped without being written.
fn unfinished() -> Result<(), Error> {
    Err(Error::Reject("the body is unfinished".to_owned()))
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
        let Some((directory, below)) = below(&path) else {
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

    async fn read_file(path: String) -> Result<Result<Vec<u8>, FilesystemError>, Error> {
        let Some((directory, below)) = below(&path) else {
            return Ok(Err(FilesystemError::NoEntry));
        };
        let opened = directory
            .open_at(
                PathFlags::empty(),
                below,
                OpenFlags::empty(),
                DescriptorFlags::READ,
            )
            .await;
        let file = match opened {
            Ok(file) => file,
            Err(error) => return Ok(Err(error)),
        };
        let (contents, end) = file.read_via_stream(0);
        let contents = drain(contents).await;
        Ok(end.await.map(|()| contents))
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

    async fn resolve(name: String) -> Result<Result<Vec<String>, LookupError>, Error> {
        let resolved = ip_name_lookup::resolve_addresses(name).await;
        Ok(resolved.map(|addresses| addresses.into_iter().map(text).collect()))
    }

    async fn write_stderr(lines: Vec<String>) -> Result<(), Error> {
        for line in lines {
            eprintln!("{line}");
        }
        Ok(())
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

    async fn open(name: String) -> Result<Option<Vec<u8>>, Error> {
        identity::open(name).await
    }

    async fn append(
        topic: String,
        key: String,
        value: Vec<u8>,
        body: Option<Body>,
    ) -> Result<Result<u64, Error>, Error> {
        let (contents, write) = match body {
            Some(Body { bytes, finished }) => {
                let (mut stream, read) = wit_stream::new::<u8>();
                let (end, ended) = wit_future::new::<Result<(), Error>>(unfinished);
                let write = async move {
                    stream.write_all(bytes).await;
                    drop(stream);
                    if finished {
                        drop(end.write(Ok(())).await);
                    } else {
                        drop(end);
                    }
                };
                (Some((read, ended)), Some(write))
            }
            None => (None, None),
        };
        let put = database::Put {
            topic,
            key: Some(key),
            value: Some(value),
            body: contents,
            expected: None,
        };
        let write = async move {
            if let Some(write) = write {
                write.await;
            }
        };
        let (appended, ()) = futures::join!(database::append(vec![put]), write);
        let conflicted = |_| Error::Reject("an unconditional append conflicted".to_owned());
        Ok(appended.and_then(|appended| appended.map_err(conflicted)))
    }

    async fn read(hash: Vec<u8>) -> Result<Result<Vec<u8>, Error>, Error> {
        let read = async {
            let (stream, ended) = database::read(hash).await?;
            let bytes = drain(stream).await;
            ended.await?;
            Ok(bytes)
        };
        Ok(read.await)
    }

    async fn fold(offset: u64) -> Result<Vec<(String, u64, Vec<u8>)>, Error> {
        use ::locket::Topic;
        use ::locket::schema;
        use ::locket::schema::certificate::Certificate;
        use ::locket::schema::database::{Start, Table};

        let certificates = Topic::<Certificate>::new();
        let mut newest = certificates.subscribe(Start::Newest).await?;
        let mut table = Table::default();
        let reached = newest.reach(&mut table, offset.into()).await;
        reached?;
        let rows = table.iter().filter_map(|(key, event)| {
            let value = event.value.as_ref().map(schema::encode);
            Some((
                key?.to_owned(),
                event.offset.into(),
                value.unwrap_or_default(),
            ))
        });
        Ok(rows.collect())
    }
}
