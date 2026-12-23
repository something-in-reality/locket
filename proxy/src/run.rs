//! The component's run: the loopback services of its host, the declarations and certificates as
//! they arrive, and, on the proxy, the public ports and the orders.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use locket::schema::declaration::Declaration;
use locket::schema::proxy::{HTTP, Table};
use locket::schema::{Error, Name, Result, setting};

use crate::certificates::{self, Certificates};
use crate::orders::{LOOK, Orders};
use crate::relay;
use crate::state::{self, Served};

/// The wait before the ports that could not be listened on are tried again.
const LISTEN: Duration = Duration::from_secs(60);

/// The invariant of following the declarations: their stream never ends.
const ENDLESS: &str = "the declarations never end";

/// Runs the component until it may no longer read the declarations: its loopback services, the
/// certificates, and, where it is the proxy, the public ports and the orders.
///
/// Returns the error of the declarations, so that the kernel restarts the component.
pub(crate) async fn run() -> Error {
    let host = match locket::setting::<Name>(setting::HOST) {
        Ok(host) => host,
        Err(error) => return error.into(),
    };
    wit_bindgen::spawn_local(loopback());
    match serve(host).await {
        Ok(never) => match never {},
        Err(error) => error,
    }
}

/// Listens on a port, and serves each connection to it.
type Listen = fn(u16) -> std::result::Result<(), wasip3::sockets::types::ErrorCode>;

/// Listens for the relay's access checks, before any declaration, and again after each [`LISTEN`]
/// while the port is held, as by the instance this one replaces.
async fn loopback() {
    let port = match locket::setting(relay::RELAY_ACCESS) {
        Ok(port) => port,
        Err(error) => return eprintln!("answering no access check of the relay: {error}"),
    };
    let mut listening = BTreeSet::new();
    while !listen(&[(port, relay::listen)], &mut listening) {
        locket::sleep(LISTEN).await;
    }
}

/// Serves each declaration as it arrives, as `host`, with the certificates known by then, and, where
/// the host is the proxy, orders those that are due. Nothing is ordered before the topic of the
/// certificates has been read, because it may hold them. A port that another program holds, such as
/// the instance this one replaces, is tried again after [`LISTEN`].
///
/// # Errors
///
/// Returns the error of the declarations that ends it.
async fn serve(host: Name) -> Result<Infallible> {
    let mut declarations = locket::declarations();
    let mut certificates = Certificates::default();
    let mut orders = Orders::default();
    let mut listening = BTreeSet::new();
    let newest = declarations.next().await.expect(ENDLESS)?;
    let mut served = declared(&host, &newest.declaration);
    loop {
        let listens = listen(&public(&served), &mut listening);
        let chains = orders.chains(certificates.table());
        certificates::apply(&served, &chains).await;
        let look = if served.proxy() && certificates.table().is_complete() {
            orders.order(served.table.names(), &chains).await
        } else {
            LOOK
        };
        let wait = if listens { look } else { look.min(LISTEN) };
        tokio::select! {
            biased;
            newer = declarations.next() => {
                served = declared(&host, &newer.expect(ENDLESS)?.declaration);
            }
            () = certificates.changed() => {}
            () = orders.ended() => {}
            () = locket::sleep(wait) => {}
        }
    }
}

/// Serves `declaration` from now on, as `host`, and returns what is served.
fn declared(host: &Name, declaration: &Arc<Declaration>) -> Arc<Served> {
    let table = Table::of(declaration).unwrap_or_else(|conflict| {
        eprintln!("serving no hostname: {conflict}");
        Table::default()
    });
    let served = Arc::new(Served {
        host: host.clone(),
        declaration: Arc::clone(declaration),
        table,
    });
    state::serve(Arc::clone(&served));
    served
}

/// Returns each public port the host listens on while `served` is served, with how it listens:
/// on the proxy, port 80 and each port of the table; elsewhere, none.
fn public(served: &Served) -> Vec<(u16, Listen)> {
    if !served.proxy() {
        return Vec::new();
    }
    let ports = [HTTP].into_iter().chain(served.table.ports.keys().copied());
    ports
        .map(|port| (port, crate::inbound::listen as Listen))
        .collect()
}

/// Listens on each of `ports` that `listening` does not hold yet, and returns whether it listens
/// on all of them. A port that another program holds, such as the instance this one replaces, is
/// tried again after [`LISTEN`]. A public port, once listened on, is kept: the table
/// decides what each connection reaches.
fn listen(ports: &[(u16, Listen)], listening: &mut BTreeSet<u16>) -> bool {
    let mut all = true;
    for &(port, listen) in ports {
        if listening.contains(&port) {
            continue;
        }
        match listen(port) {
            Ok(()) => {
                listening.insert(port);
            }
            Err(code) => {
                eprintln!("failed to listen on port {port}: {code}");
                all = false;
            }
        }
    }
    all
}
