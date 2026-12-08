//! TLS 1.3 handshakes in memory, client and server both on one side, so only their computation
//! is timed: ring and rustls-rustcrypto in the guest against ring natively. rustls-rustcrypto, the
//! pure-Rust provider, builds for wasm32-wasip3 without a C compiler.

use std::sync::Arc;
use std::time::Instant;

use edge::State;
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, ServerConnection};
use wasmtime_wasi::WasiCtx;

/// The handshakes timed on each side.
const COUNT: u32 = 100;

/// Runs `count` handshakes in memory natively, on ring.
fn native(pki: &super::Pki, count: u32) {
    let server = Arc::new(super::passthrough::server_config(pki));
    let mut client = super::passthrough::client_config(&pki.authority);
    client.resumption = rustls::client::Resumption::disabled();
    let client = Arc::new(client);
    for _ in 0..count {
        let name = ServerName::try_from(super::SITE).expect("a name");
        let mut client = ClientConnection::new(Arc::clone(&client), name).expect("a client");
        let mut server = ServerConnection::new(Arc::clone(&server)).expect("a server");
        while client.is_handshaking() || server.is_handshaking() {
            let mut bytes = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut bytes).expect("written");
            }
            server.read_tls(&mut bytes.as_slice()).expect("read");
            server.process_new_packets().expect("processed");
            let mut bytes = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut bytes).expect("written");
            }
            client.read_tls(&mut bytes.as_slice()).expect("read");
            client.process_new_packets().expect("processed");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn handshakes_in_memory_in_the_guest_against_native() {
    let pki = super::pki(&[super::SITE]);
    let instance = super::start("handshake", State::new(WasiCtx::builder().build())).await;
    let handshakes = instance
        .func::<(String, u32, String, String, String), (Result<String, String>,)>("handshakes")
        .await
        .expect("`handshakes`");
    let per = |started: Instant| started.elapsed().as_secs_f64() * 1000.0 / f64::from(COUNT);
    for provider in ["ring", "rustcrypto"] {
        let arguments = |count| {
            let pki = (
                pki.certificate.clone(),
                pki.key.clone(),
                pki.authority.clone(),
            );
            (provider.to_owned(), count, pki.0, pki.1, pki.2)
        };
        let (warmed,) = instance
            .call_func(handshakes, arguments(5))
            .await
            .expect("the guest answers");
        let suite = warmed.expect("a handshake");
        let started = Instant::now();
        let (timed,) = instance
            .call_func(handshakes, arguments(COUNT))
            .await
            .expect("the guest answers");
        timed.expect("a handshake");
        println!(
            "in memory, {provider} in the guest: {suite}, {:.3} ms a handshake",
            per(started)
        );
    }
    native(&pki, 5);
    let started = Instant::now();
    native(&pki, COUNT);
    println!(
        "in memory, ring natively: {:.3} ms a handshake",
        per(started)
    );
}
