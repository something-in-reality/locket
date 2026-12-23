//! `proxy`: the locket's one door to the internet, in both directions, and the only component with sockets.
//!
//! On the host that the files name it answers the internet (`inbound`) and orders the certificates
//! (`orders`). On every host it sends the requests of the host's components (`out`), carries a connection
//! to the port that serves it (`carry`), writes the certificates that the host's modules use
//! (`certificates`) and answers the relay's access check (`relay`).

use bindings::exports::locket::proxy::proxy::Guest as Peer;
use bindings::exports::wasi::cli::run::Guest as Run;
use bindings::exports::wasi::http::client::Guest as Client;
use locket::types::Error as Refusal;
use wasip3::http::types::{ErrorCode, Request, Response};
use wit_bindgen::StreamReader;

mod acme;
mod carry;
mod certificates;
#[cfg(fuzzing)]
pub mod fuzz;
mod hello;
mod inbound;
mod io;
mod orders;
mod out;
mod refusal;
mod relay;
mod run;
mod state;
mod tcp;
mod web;

#[expect(
    unsafe_code,
    reason = "wit-bindgen generates the canonical ABI's unsafe glue"
)]
mod bindings {
    use super::Proxy;

    wit_bindgen::generate!({
        path: ["../core/locket/wit", "world.wit"],
        world: "locket:proxy-component/proxy",
        with: {
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:sockets/types@0.3.2": ::wasip3::sockets::types,
            "wasi:sockets/ip-name-lookup@0.3.2": ::wasip3::sockets::ip_name_lookup,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:key/open@3.0.0": ::locket::key::open,
            "locket:database/types@3.0.0": ::locket::database::types,
            "locket:database/read@3.0.0": ::locket::database::read,
            "locket:database/write@3.0.0": ::locket::database::write,
            "locket:kernel/host@3.0.0": ::locket::host,
            "locket:kernel/apps@3.0.0": generate,
            "locket:proxy/proxy@3.0.0": generate,
            "wasi:cli/run@0.3.2": generate,
            "wasi:http/client@0.3.2": generate,
        },
    });

    export!(Proxy with_types_in self);
}

struct Proxy;

impl Run for Proxy {
    async fn run() -> Result<(), ()> {
        let ended = run::run().await;
        eprintln!("proxy stopped: {}", locket::schema::Report::new(&ended));
        Err(())
    }
}

impl Client for Proxy {
    async fn send(request: Request) -> Result<Response, ErrorCode> {
        out::send(request).await
    }
}

impl Peer for Proxy {
    async fn connect(
        host: String,
        port: u16,
        header: Option<Vec<u8>>,
        sent: StreamReader<u8>,
    ) -> Result<StreamReader<u8>, Refusal> {
        Ok(carry::accept(&host, port, header, sent).await?)
    }
}
