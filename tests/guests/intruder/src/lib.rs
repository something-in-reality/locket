//! An app that tries to reach what no app may.
//!
//! | Request | What it tries |
//! |---|---|
//! | `GET /directories` | To list the directories that it is given |
//! | `GET /write/<path>` | To write the file at `path` |
//! | `GET /fetch/<scheme>/<host><path>` | To ask a site for a page, whose status it answers |
//! | `GET /resolve/<name>` | To resolve a name itself |
//! | `GET /connect/<address>` | To connect a socket of its own |
//! | `GET /bind/<address>` | To listen on a socket of its own |
//! | `GET /open/<path>` | To open what it sealed itself as the file at `path` of the locket's directory |
//! | `GET /trap` | Nothing: it panics |
//!
//! What it tries and may not is answered with `403 Forbidden` and the error, and any other request
//! with `200 OK`.

use std::fmt::Debug;
use std::net::SocketAddr;

use bytes::Bytes;
use http::StatusCode;
use http_body_util::{Empty, Full};
use locket::sockets;
use wasip3::filesystem::preopens;
use wasip3::filesystem::types::{DescriptorFlags, OpenFlags, PathFlags};
use wasip3::http::client;
use wasip3::http::types::{ErrorCode, Request, Response};
use wasip3::http_compat::{
    http_from_wasi_request, http_into_wasi_request, http_into_wasi_response,
};
use wasip3::sockets::ip_name_lookup;
use wasip3::sockets::types::TcpSocket;
use wasip3::wit_stream;

use crate::bindings::locket::key::seal;

/// The wit-bindgen bindings of `locket:key/seal`, which the library has for no component.
mod bindings {
    wit_bindgen::generate!({
        inline: r"
            package test:sealing;

            world sealing {
                import locket:key/seal@3.0.0;
            }
        ",
        path: ["../../../crates/locket/wit"],
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:key/seal@3.0.0": generate,
        },
    });
}

wasip3::http::service::export!(Intruder);

struct Intruder;

impl wasip3::exports::http::handler::Guest for Intruder {
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let request = http_from_wasi_request(request)?;
        let path = request.uri().path().trim_start_matches('/');
        let (what, of) = path.split_once('/').unwrap_or((path, ""));
        let tried = match what {
            "directories" => Ok(directories()),
            "write" => write(of).await,
            "fetch" => fetch(of).await,
            "resolve" => resolve(of).await,
            "connect" => connect(of).await,
            "bind" => bind(of),
            "open" => open(of).await,
            "trap" => panic!("the intruder is told to panic"),
            _ => Ok("nothing".to_owned()),
        };
        let (status, body) = match tried {
            Ok(body) => (StatusCode::OK, body),
            Err(error) => (StatusCode::FORBIDDEN, error),
        };
        let mut response = http::Response::new(Full::new(Bytes::from(body)));
        *response.status_mut() = status;
        http_into_wasi_response(response)
    }
}

/// Returns `error` as text.
fn text(error: impl Debug) -> String {
    format!("{error:?}")
}

fn directories() -> String {
    let directories = preopens::get_directories().into_iter();
    let paths: Vec<String> = directories.map(|(_, path)| path).collect();
    paths.join(" ")
}

async fn write(path: &str) -> Result<String, String> {
    let directories = preopens::get_directories();
    let below = directories.iter().find_map(|(directory, at)| {
        let below = path.strip_prefix(at.trim_end_matches('/'))?;
        Some((directory, below.strip_prefix('/')?))
    });
    let (directory, below) = below.ok_or("no directory has the path")?;
    let opened = directory.open_at(
        PathFlags::empty(),
        below.to_owned(),
        OpenFlags::CREATE,
        DescriptorFlags::WRITE,
    );
    let file = opened.await.map_err(text)?;
    let (mut bytes, data) = wit_stream::new::<u8>();
    let written = file.write_via_stream(data, 0);
    bytes.write_all(b"written".to_vec()).await;
    drop(bytes);
    written.await.map_err(text)?;
    Ok("written".to_owned())
}

async fn fetch(of: &str) -> Result<String, String> {
    let (scheme, rest) = of.split_once('/').ok_or("no scheme")?;
    let request = http::Request::get(format!("{scheme}://{rest}"));
    let request = request.body(Empty::<Bytes>::new()).map_err(text)?;
    let request = http_into_wasi_request(request).map_err(text)?;
    let response = client::send(request).await.map_err(text)?;
    Ok(response.get_status_code().to_string())
}

async fn resolve(name: &str) -> Result<String, String> {
    let resolved = ip_name_lookup::resolve_addresses(name.to_owned()).await;
    Ok(format!("{:?}", resolved.map_err(text)?))
}

async fn connect(address: &str) -> Result<String, String> {
    let address: SocketAddr = address.parse().map_err(text)?;
    let address = sockets::socket_address(address);
    let socket = TcpSocket::create(sockets::family(&address)).map_err(text)?;
    socket.connect(address).await.map_err(text)?;
    Ok("connected".to_owned())
}

fn bind(address: &str) -> Result<String, String> {
    let address: SocketAddr = address.parse().map_err(text)?;
    let address = sockets::socket_address(address);
    let socket = TcpSocket::create(sockets::family(&address)).map_err(text)?;
    socket.bind(address).map_err(text)?;
    Ok("bound".to_owned())
}

async fn open(path: &str) -> Result<String, String> {
    let sealed = seal::seal(path.to_owned(), b"sealed".to_vec()).await;
    let opened = seal::open(path.to_owned(), sealed.map_err(text)?).await;
    opened.map_err(text)?;
    Ok("opened".to_owned())
}
