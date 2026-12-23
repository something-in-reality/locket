//! `proxy`: the locket's one door to the internet, in both directions. It is the only component
//! with sockets, and runs on every host.
//!
//! **In.** On the host that the declaration names as its proxy, it listens on port 80, which
//! redirects to HTTPS, and on each public port of the declaration's
//! [`Table`](locket::schema::proxy::Table) (`inbound`). A connection to a named port is routed by
//! its ClientHello (`hello`): one that offers `acme-tls/1` is an ACME challenge, answered here
//! (`acme`); otherwise the hostname it names decides. TLS ends here for an app's hostname, whose
//! requests go to the app by name through `locket:kernel/apps` (`web`), and for a module's port
//! marked `terminate`. Every connection to a module's port is carried, with a PROXY protocol
//! header, to the proxy of the host that serves it, which connects to the port on its loopback
//! address (`carry`).
//!
//! **Certificates.** The proxy orders each hostname's certificate over
//! ACME and publishes its chain on `locket.certificate.v1`; each key is derived from the locket's
//! key by the command and sealed to the hosts that use it, as the item `key:<hostname>`. The proxy
//! serves a chain as soon as it is issued, and stores it until the database has it (`orders`). Every
//! instance follows the topic: the proxy serves each chain whose key it holds, and the host whose
//! modules serve a hostname writes its key and chain to files for them (`certificates`). The
//! declaration is served whether the topic can be read or not.
//!
//! **Out.** It exports `wasi:http/client`, to which the kernel links every component's
//! `wasi:http/client`, having admitted each request by the caller's connection. It resolves the
//! name, refuses every local address, and sends the request over TLS (`out`).
//!
//! On every host it answers the relay's access check (`relay`).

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

/// The wit-bindgen bindings for the world in `world.wit`, and the exports of [`Proxy`].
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

/// The component.
struct Proxy;

impl Run for Proxy {
    /// Serves the declarations as they arrive, and returns only if the component may not read
    /// them.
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
