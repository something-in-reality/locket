//! The component's run: its host's loopback services, the declarations and certificates as they arrive,
//! and, on the proxy, the public ports and the orders.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use locket::schema::declaration::Declaration;
use locket::schema::proxy::{HTTP, Table};
use locket::schema::{Error, Name, Result, setting};

use crate::certificates::{self, Certificates};
use crate::orders::{Known, LOOK, Orders};
use crate::relay;
use crate::state::{self, Served};

/// The wait before a port that another program holds, as the instance that this one replaces does, is tried
/// again.
const LISTEN: Duration = Duration::from_secs(60);

const ENDLESS: &str = "the declarations never end";

/// Returns the error of the declarations that ends the component, which the kernel starts again.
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

type Listen = fn(u16) -> std::result::Result<(), wasip3::sockets::types::ErrorCode>;

/// Listens for the relay's access checks, before any declaration.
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

/// Serves each declaration as it arrives, with the certificates known by then, and looks at both again
/// every [`LOOK`]. Nothing is ordered before their topic has been read, because it may hold them.
async fn serve(host: Name) -> Result<Infallible> {
    let mut declarations = locket::declarations();
    let mut certificates = Certificates::default();
    let mut orders = Orders::default();
    let mut issued = orders.issued();
    let mut listening = BTreeSet::new();
    let newest = declarations.next().await.expect(ENDLESS)?;
    let mut served = declared(&host, &newest.declaration);
    loop {
        let listens = listen(&public(&served), &mut listening);
        let table = certificates.table();
        let ordered = served.proxy() && table.is_complete();
        let names = ordered.then(|| served.table.names().into_iter().cloned());
        let known = Known {
            names: names.into_iter().flatten().collect(),
            chains: certificates::chains(table),
            position: table.position(),
        };
        let mut chains = known.chains.clone();
        orders.order(known);
        chains.extend(issued.borrow_and_update().clone());
        certificates::apply(&served, &chains).await;
        let wait = if listens { LOOK } else { LISTEN };
        tokio::select! {
            biased;
            newer = declarations.next() => {
                served = declared(&host, &newer.expect(ENDLESS)?.declaration);
            }
            () = certificates.changed() => {}
            Ok(()) = issued.changed() => {}
            () = locket::sleep(wait) => {}
        }
    }
}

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

/// Returns each public port that the host listens on while `served` is served.
fn public(served: &Served) -> Vec<(u16, Listen)> {
    if !served.proxy() {
        return Vec::new();
    }
    let ports = [HTTP].into_iter().chain(served.table.ports.keys().copied());
    ports
        .map(|port| (port, crate::inbound::listen as Listen))
        .collect()
}

/// Listens on each of `ports` that `listening` does not hold yet, and returns whether it listens on all of
/// them. A port is kept once it is listened on: the table decides what each connection reaches.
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
