//! `rest-server`: restic's REST backend, API v2, on a port of loopback, served from the container
//! `locket:backup@1`.
//!
//! Run once loaded, it listens on `127.0.0.1` at its setting [`PORT`] and serves each connection
//! as HTTP/1.1 ([`serve`]). It serves one repository, its host's, at the path of the host's name:
//! `rest:http://127.0.0.1:<port>/<host>/` is the URL restic or rustic is handed.

pub mod serve;

use std::net::{Ipv4Addr, SocketAddr};
use std::rc::Rc;

use bindings::exports::wasi::cli::run;
use locket::schema::{Error, Name, Report, Result};
use locket::setting;
use locket::tcp::Listener;
use serve::Repository;

/// The setting that holds the port of loopback the backend listens on.
pub const PORT: &str = "port";

/// The component: it exports `wasi:cli/run`.
struct RestServer;

impl run::Guest for RestServer {
    async fn run() -> std::result::Result<(), ()> {
        let error = match serve().await {
            Ok(()) => Error::Retry("the listener ended".into()),
            Err(error) => error,
        };
        eprintln!("backend stopped: {}", Report::new(&error));
        Err(())
    }
}

/// Listens on the backend's address and serves each connection, each as a task of its own, until
/// the listener ends.
async fn serve() -> Result<()> {
    let port: u16 = setting(PORT)?;
    let host: Name = setting(locket::schema::setting::HOST)?;
    let repository = Rc::new(Repository::open(host).await?);
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut listener = Listener::bind(address)
        .map_err(|error| Error::Retry(format!("{address} unavailable: {error}")))?;
    while let Some(tcp) = listener.accept().await {
        let repository = Rc::clone(&repository);
        wit_bindgen::spawn_local(async move {
            if let Err(error) = repository.serve(tcp).await {
                eprintln!("connection ended: {error}");
            }
        });
    }
    Ok(())
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`RestServer`].
mod bindings {
    #![allow(unsafe_code)]

    use super::RestServer;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:rest-server-component/rest-server",
        with: {
            "locket:blobstore/types@0.1.0": ::locket::blobstore::types,
            "locket:blobstore/container@0.1.0": ::locket::blobstore::container,
            "locket:blobstore/blobstore@0.1.0": ::locket::blobstore::blobstore,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:sockets/types@0.3.2": ::wasip3::sockets::types,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(RestServer with_types_in self);
}
