//! The component's run: the loopback services of its host, the declarations and certificates as
//! they arrive, and, on the edge, the public ports and the orders.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use locket::schema::declaration::Declaration;
use locket::schema::edge::{HTTP, Table};
use locket::schema::{Error, Name, Report, Result, setting};

use crate::certificates::{self, Certificates};
use crate::egress::Tokens;
use crate::orders::{LOOK, Orders};
use crate::state::{self, Served};
use crate::{proxy, relay};

/// The wait before the ports that could not be listened on are tried again.
const LISTEN: Duration = Duration::from_secs(60);

/// The invariant of following the declarations: their stream never ends.
const ENDLESS: &str = "the declarations never end";

/// Runs the component until it may no longer read the declarations: on a host, its loopback
/// services, the certificates, and, where it is the edge, the public ports and the orders. In the
/// operator's kernel it only sends requests, through its exports.
///
/// Returns the error of the declarations, so that the kernel restarts the component.
pub(crate) async fn run() -> Error {
    let host = match locket::optional_setting::<Name>(setting::HOST) {
        Ok(Some(host)) => host,
        Ok(None) => return pending().await,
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

/// The services of every host's loopback address: the setting of each one's port, and how it
/// listens.
const LOOPBACK: [(&str, Listen); 2] = [
    (proxy::PROXY, proxy::listen),
    (relay::RELAY_ACCESS, relay::listen),
];

/// Listens on the port of each service of [`LOOPBACK`], before any declaration, and again after
/// each [`LISTEN`] while a port is held, as by the instance this one replaces.
async fn loopback() {
    let ports: Vec<(u16, Listen)> = (LOOPBACK.iter())
        .filter_map(|&(setting, listen)| match locket::setting::<u16>(setting) {
            Ok(port) => Some((port, listen)),
            Err(error) => {
                eprintln!("no loopback port: {error}");
                None
            }
        })
        .collect();
    let mut listening = BTreeSet::new();
    while !listen(&ports, &mut listening) {
        locket::sleep(LISTEN).await;
    }
}

/// Serves each declaration as it arrives, as `host`, with the certificates known by then, and, where
/// the host is the edge, orders those that are due. Nothing is ordered before the topic of the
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
    let mut served = declared(&host, &newest.declaration).await;
    loop {
        let listens = listen(&public(&served), &mut listening);
        let chains = orders.chains(certificates.table());
        certificates::apply(&served, &chains).await;
        let look = if served.edge() && certificates.table().is_complete() {
            orders.order(served.table.names(), &chains).await
        } else {
            LOOK
        };
        let wait = if listens { look } else { look.min(LISTEN) };
        tokio::select! {
            biased;
            newer = declarations.next() => {
                served = declared(&host, &newer.expect(ENDLESS)?.declaration).await;
            }
            () = certificates.changed() => {}
            () = orders.ended() => {}
            () = locket::sleep(wait) => {}
        }
    }
}

/// Serves `declaration` from now on, as `host`, and returns what is served.
async fn declared(host: &Name, declaration: &Arc<Declaration>) -> Arc<Served> {
    let table = Table::of(declaration).unwrap_or_else(|conflict| {
        eprintln!("serving no hostname: {conflict}");
        Table::default()
    });
    let served = Arc::new(Served {
        host: host.clone(),
        declaration: Arc::clone(declaration),
        table,
        tokens: tokens(declaration, host).await,
    });
    state::serve(Arc::clone(&served));
    served
}

/// Returns the tokens of the units `declaration` lists for `host`, each written where its unit
/// reads it. A unit whose token cannot be derived is served none.
async fn tokens(declaration: &Declaration, host: &Name) -> Tokens {
    let units = (declaration.hosts.get(host))
        .into_iter()
        .flat_map(|host| host.egress.keys());
    let tokens = match Tokens::derive(units).await {
        Ok(tokens) => tokens,
        Err(error) => {
            eprintln!("serving no unit of the proxy: {}", Report::new(&error));
            return Tokens::default();
        }
    };
    if let Err(error) = tokens.write().await {
        eprintln!(
            "failed to write the tokens of the proxy: {}",
            Report::new(&error)
        );
    }
    tokens
}

/// Returns each public port the host listens on while `served` is served, with how it listens:
/// on the edge, port 80 and each port of the table; elsewhere, none.
fn public(served: &Served) -> Vec<(u16, Listen)> {
    if !served.edge() {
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
