//! `edge`: the locket's one door to the internet, in both directions. It is the only component
//! with sockets, and runs on every host and in the operator's kernel.
//!
//! **In.** On the host that the declaration names as its edge, it listens on port 80, which redirects
//! to HTTPS, and on each public port of the declaration's [`Table`](locket::schema::edge::Table)
//! (`inbound`). A connection to a named port is routed by its ClientHello (`hello`): one that offers `acme-tls/1`
//! is an ACME challenge, answered here (`acme`); otherwise the hostname it
//! names decides. TLS ends here for an app's hostname, whose requests go to the app by name through
//! `locket:kernel/apps` (`web`), and for a module's port marked `terminate`. Every connection to a
//! module's port is carried, with a PROXY protocol header, to the edge of the host that serves it,
//! which connects to the port on its loopback address (`carry`).
//!
//! **Certificates.** The edge orders each hostname's certificate over
//! ACME and publishes its chain on `locket.certificate.v1`; each key is derived from the locket's
//! key by the command and sealed to the hosts that use it, as the item `key:<hostname>`. The edge
//! serves a chain as soon as it is issued, and stores it until the database has it (`orders`). Every
//! instance follows the topic: the edge serves each chain whose key it holds, and the host whose
//! modules serve a hostname writes its key and chain to files for them (`certificates`). The
//! declaration is served whether the topic can be read or not.
//!
//! **Out.** It exports `wasi:http/client`, to which the kernel links every component's
//! `wasi:http/client`, having admitted each request by the caller's connection. It resolves the
//! name, refuses every local address, and sends the request over TLS (`out`). On every host it runs
//! a proxy for host software, `CONNECT` and SOCKS5 on the loopback address, which reaches the
//! internet from the edge for each unit of its host that the declaration lists, with the
//! unit's token (`egress`) (`proxy`), and answers the relay's access check (`relay`).

use bindings::exports::locket::edge::edge::{Guest as Peer, Target};
use bindings::exports::wasi::cli::run::Guest as Run;
use bindings::exports::wasi::http::client::Guest as Client;
use locket::types::Error as Refusal;
use wasip3::http::types::{ErrorCode, Request, Response};
use wit_bindgen::StreamReader;

mod acme;
mod carry;
mod certificates;
mod egress;
#[cfg(fuzzing)]
pub mod fuzz;
mod hello;
mod inbound;
mod io;
mod orders;
mod out;
mod proxy;
mod refusal;
mod relay;
mod run;
mod state;
mod tcp;
mod web;

/// The wit-bindgen bindings for the world in `world.wit`, and the exports of [`Edge`].
#[expect(
    unsafe_code,
    reason = "wit-bindgen generates the canonical ABI's unsafe glue"
)]
mod bindings {
    use super::Edge;

    wit_bindgen::generate!({
        path: ["../../crates/locket/wit", "world.wit"],
        world: "locket:edge-component/edge",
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
            "locket:key/derive@3.0.0": ::locket::key::derive,
            "locket:key/open@3.0.0": ::locket::key::open,
            "locket:database/types@3.0.0": ::locket::database::types,
            "locket:database/read@3.0.0": ::locket::database::read,
            "locket:database/write@3.0.0": ::locket::database::write,
            "locket:kernel/host@3.0.0": ::locket::host,
            "locket:kernel/apps@3.0.0": generate,
            "locket:edge/edge@3.0.0": generate,
            "wasi:cli/run@0.3.2": generate,
            "wasi:http/client@0.3.2": generate,
        },
    });

    export!(Edge with_types_in self);
}

/// The component.
struct Edge;

impl Run for Edge {
    /// Serves the declarations as they arrive, and returns only if the component may not read
    /// them.
    async fn run() -> Result<(), ()> {
        let ended = run::run().await;
        eprintln!("edge stopped: {}", locket::schema::Report::new(&ended));
        Err(())
    }
}

impl Client for Edge {
    async fn send(request: Request) -> Result<Response, ErrorCode> {
        out::send(request).await
    }
}

impl Peer for Edge {
    async fn connect(
        host: String,
        target: Target,
        header: Option<Vec<u8>>,
        sent: StreamReader<u8>,
    ) -> Result<StreamReader<u8>, Refusal> {
        let target = match target {
            Target::Port(port) => carry::Target::Port(port),
            Target::Internet(internet) => carry::Target::Internet(internet),
        };
        Ok(carry::accept(&host, target, header, sent).await?)
    }
}
