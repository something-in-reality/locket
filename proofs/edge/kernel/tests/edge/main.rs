//! The edge as components, each proof a module.
//!
//! The guests are built first, by `proofs/edge/guests.sh`, and read from
//! `proofs/edge/target/wasm32-wasip3/release`. The measurements print with `--nocapture`, and are
//! taken alone with `--test-threads 1`:
//!
//! ```sh
//! proofs/edge/guests.sh
//! nix/cg test --manifest-path proofs/edge/Cargo.toml -- --nocapture --test-threads 1
//! ```

mod acme;
mod blobs;
mod cost;
mod gateway;
mod handshake;
mod passthrough;

use std::collections::BTreeMap;
use std::future::Future;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, Once};
use std::time::Duration;

use edge::web::{Handler, Router, Routes};
use edge::{Instance, State};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use wasmtime::Engine;
use wasmtime::component::{Component, Linker};
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::sockets::SocketAddrUse;

/// The engine and linker every test shares, and each guest compiled once.
struct Edge {
    engine: Engine,
    linker: Linker<State>,
    components: Mutex<BTreeMap<String, Component>>,
}

static EDGE: LazyLock<Edge> = LazyLock::new(|| {
    let engine = edge::engine().expect("the engine");
    let linker = edge::linker(&engine).expect("the linker");
    Edge {
        engine,
        linker,
        components: Mutex::default(),
    }
});

/// Installs ring as rustls's provider for the native clients and servers.
fn ring() {
    static RING: Once = Once::new();
    RING.call_once(|| {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Returns the path of the built guest `name`.
fn guest(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/wasm32-wasip3/release")
        .join(format!("guest_{name}.wasm"))
}

/// Returns the guest `name`, compiled.
fn component(name: &str) -> Component {
    let mut components = EDGE.components.lock().expect("the cache's lock");
    let component = components.entry(name.to_owned()).or_insert_with(|| {
        let path = guest(name);
        Component::from_file(&EDGE.engine, &path)
            .unwrap_or_else(|error| panic!("guest `{}`: {error:#}", path.display()))
    });
    component.clone()
}

/// Starts the guest `name`'s one instance in a store of `state`.
async fn start(name: &str, state: State) -> Instance<State> {
    edge::start(&EDGE.engine, &EDGE.linker, &component(name), state)
        .await
        .unwrap_or_else(|error| panic!("guest `{name}` starts: {error:#}"))
}

/// Returns a port no socket holds now.
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    listener.local_addr().expect("its address").port()
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// A certificate authority, and a certificate it issued.
struct Pki {
    authority: String,
    certificate: String,
    key: String,
}

/// Returns an authority and a certificate it issued for `names`.
fn pki(names: &[&str]) -> Pki {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let issuer = CertifiedIssuer::self_signed(params, KeyPair::generate().expect("a key"))
        .expect("an authority");
    let key = KeyPair::generate().expect("a key");
    let names = names
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    let certificate = CertificateParams::new(names)
        .expect("names")
        .signed_by(&key, &issuer)
        .expect("a certificate");
    Pki {
        authority: issuer.as_ref().pem(),
        certificate: certificate.pem(),
        key: key.serialize_pem(),
    }
}

/// The name `service` holds.
const SITE: &str = "site.example";

/// The caller the kernel names for a request the gateway forwards.
const GATEWAY: &str = "component:gateway@local";

/// A gateway serving on `port`, granted to listen there and to connect to the ports of
/// `passthrough`, and `service`, which holds [`SITE`].
struct Gateway {
    instance: Arc<Instance<State>>,
    port: u16,
    pki: Pki,
}

/// Starts `service` and a gateway that routes [`SITE`] to it, serving with a certificate for
/// [`SITE`] and `names`; returns once the gateway accepts connections.
async fn gateway(
    names: &[&str],
    passthrough: Vec<(String, u16)>,
    client: edge::web::Client,
) -> Gateway {
    let service = Arc::new(start("service", State::new(WasiCtx::builder().build())).await);
    let service = Handler::new(service)
        .await
        .expect("`service` exports a handler");
    let routes = Routes::default();
    routes
        .write()
        .expect("the routes")
        .insert(SITE.to_owned(), service);

    let port = free_port();
    let connects: Vec<u16> = passthrough.iter().map(|(_, port)| *port).collect();
    let mut wasi = WasiCtx::builder();
    wasi.allow_tcp(true);
    wasi.socket_addr_check(move |address, using| {
        let granted = match using {
            // A connect binds the wildcard address first.
            SocketAddrUse::TcpBind if address.port() == 0 => !connects.is_empty(),
            SocketAddrUse::TcpBind | SocketAddrUse::TcpListen => address.port() == port,
            SocketAddrUse::TcpAccept => true,
            SocketAddrUse::TcpConnect => {
                address.ip().is_loopback() && connects.contains(&address.port())
            }
            _ => false,
        };
        Box::pin(async move { granted })
    });
    wasi.inherit_stderr();
    let mut state = State::new(wasi.build());
    state.router = Router {
        routes,
        caller: GATEWAY.to_owned(),
    };
    state.client = client;
    let instance = Arc::new(start("gateway", state).await);

    let mut all = vec![SITE];
    all.extend_from_slice(names);
    let pki = pki(&all);
    let serve = instance
        .func::<(u16, String, String, Vec<(String, u16)>), (Result<(), String>,)>("serve")
        .await
        .expect("`serve`");
    let serving = Arc::clone(&instance);
    let (certificate, key) = (pki.certificate.clone(), pki.key.clone());
    tokio::spawn(async move {
        let served = serving
            .call_func(serve, (port, certificate, key, passthrough))
            .await;
        panic!("the gateway stopped serving: {served:?}");
    });
    within(10, async {
        while tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    Gateway {
        instance,
        port,
        pki,
    }
}
