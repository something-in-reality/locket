//! The component's run: the loopback services of its host, the declarations and certificates as
//! they arrive, and, on the orderer, the orders.

use std::collections::{BTreeMap, BTreeSet};
use std::future::pending;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::StreamExt as _;
use futures::channel::mpsc::{self, UnboundedReceiver};
use futures::future::{Either, select};
use instant_acme::Account;
use locket::schema::certificate::Certificate;
use locket::schema::edge::{HTTP, Table};
use locket::schema::{Error, Hostname, Name, Report, Result, setting};
use locket::{Followed, Topic};

use crate::certificates::{self, Key};
use crate::state::{self, Served};
use crate::{acme, proxy, relay};

/// The wait before a port that could not be listened on is tried again.
const AGAIN: Duration = Duration::from_secs(60);

/// The longest the orderer waits before it looks at its certificates again.
const LOOK: Duration = Duration::from_secs(60 * 60);

/// The wait after an order's first failure, doubled with each further failure up to
/// [`LONGEST`]: at most three failures of a name in an hour, within Let's Encrypt's limit of
/// five failed validations.
const FIRST: Duration = Duration::from_secs(15 * 60);

/// The longest wait after a failed order.
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);

/// Runs the component until it may no longer read the declarations: on a host, its loopback
/// services, the public ports where it is an edge, the certificates, and the orders where it is
/// the orderer. In the operator's kernel it only sends requests, through its exports.
///
/// Returns the error that ended it.
pub(crate) async fn run() -> Error {
    let host: Option<Name> = locket::optional_setting(setting::HOST).ok().flatten();
    let Some(host) = host else {
        return pending().await;
    };
    loopback(proxy::PROXY, proxy::listen);
    loopback(relay::RELAY_ACCESS, relay::listen);
    match serve(host).await {
        Ok(never) => match never {},
        Err(error) => error,
    }
}

/// Listens on the loopback port of `setting` with `listen`, or reports why it does not.
fn loopback(
    setting: &str,
    listen: fn(u16) -> std::result::Result<(), wasip3::sockets::types::ErrorCode>,
) {
    match locket::setting::<u16>(setting) {
        Ok(port) => {
            if let Err(code) = listen(port) {
                eprintln!("failed to listen on port {port} (`{setting}`): {code}");
            }
        }
        Err(error) => eprintln!("no loopback port: {error}"),
    }
}

/// Serves each declaration and certificate as it arrives, as `host`.
async fn serve(host: Name) -> Result<std::convert::Infallible> {
    let mut declarations = locket::declarations().await?;
    let mut certificates = Topic::<Certificate>::new().follow().await?;
    let (wake, woken) = mpsc::unbounded();
    wit_bindgen::spawn_local(order(woken));
    let mut listening = BTreeSet::new();
    let mut declaration = declarations.next().await?;
    loop {
        let table = Table::of(&declaration).unwrap_or_else(|conflict| {
            eprintln!("serving no hostname: {conflict}");
            Table::default()
        });
        state::serve(Served {
            host: Some(host.clone()),
            declaration: Arc::new(declaration),
            table,
        });
        let served = state::served().expect("a declaration is served");
        drop(wake.unbounded_send(()));
        let mut unbound = served.edge() && !listen(&served, &mut listening);
        declaration = loop {
            certificates::apply(&served, certificates.table()).await;
            let waiting = unbound;
            let again = async move {
                match waiting {
                    true => locket::sleep(AGAIN).await,
                    false => pending().await,
                }
            };
            let changed = select(
                Box::pin(declarations.next()),
                select(Box::pin(certificates.changed()), Box::pin(again)),
            );
            match changed.await {
                Either::Left((newer, _)) => break newer?,
                Either::Right((Either::Left((changed, _)), _)) => changed?,
                Either::Right((Either::Right(((), _)), _)) => {
                    unbound = !listen(&served, &mut listening);
                }
            }
        };
    }
}

/// Listens on port 80 and each port of `served`'s table that `listening` does not hold yet, and
/// returns whether it listens on all of them. A port, once listened on, is kept: the table decides
/// what each connection reaches.
fn listen(served: &Served, listening: &mut BTreeSet<u16>) -> bool {
    let ports = [HTTP].into_iter().chain(served.table.ports.keys().copied());
    let mut all = true;
    for port in ports {
        if listening.contains(&port) {
            continue;
        }
        match crate::inbound::listen(port) {
            Ok(()) => {
                listening.insert(port);
            }
            Err(code) => {
                eprintln!("failed to listen on port {port}: {code}; again in {AGAIN:?}");
                all = false;
            }
        }
    }
    all
}

/// Orders, on the orderer, each certificate that is due, and publishes its chain; follows the
/// certificates for as long as the component runs, and looks again whenever `woken` yields, as it
/// does for each declaration served.
async fn order(mut woken: UnboundedReceiver<()>) {
    let mut certificates = match Topic::<Certificate>::new().follow().await {
        Ok(certificates) => certificates,
        Err(error) => {
            eprintln!("ordering no certificate: {}", Report::new(&error));
            return;
        }
    };
    let mut orders = Orders::default();
    loop {
        let wake = match state::served() {
            Some(served) if served.orders() => orders.order(&served, &mut certificates).await,
            _ => SystemTime::now() + LOOK,
        };
        let wait = wake.duration_since(SystemTime::now()).unwrap_or_default();
        let later = select(Box::pin(locket::sleep(wait)), woken.next());
        let changed = select(Box::pin(certificates.changed()), later).await;
        if let Either::Left((Err(error), _)) = changed {
            eprintln!("ordering no certificate: {}", Report::new(&error));
            return;
        }
    }
}

/// The orderer's account and the failures of its orders, which it keeps in memory.
#[derive(Default)]
struct Orders {
    account: Option<Account>,
    /// Each hostname whose last order failed: the number of failures in a row, and when it is
    /// ordered again.
    failed: BTreeMap<Hostname, (u32, SystemTime)>,
}

impl Orders {
    /// Orders each certificate of `served`'s table that is due and not waiting after a failure,
    /// and publishes its chain on `certificates`. Returns when the next one is due.
    async fn order(
        &mut self,
        served: &Served,
        certificates: &mut Followed<Certificate>,
    ) -> SystemTime {
        let mut wake = SystemTime::now() + LOOK;
        for name in served.table.names() {
            let key = match Key::of(name) {
                Ok(Some(key)) => key,
                Ok(None) => {
                    eprintln!("no key for the certificate of `{name}`");
                    continue;
                }
                Err(error) => {
                    eprintln!("the key of `{name}` is not used: {error}");
                    continue;
                }
            };
            let chain = (certificates.table().get(name.as_str()))
                .and_then(|record| record.value.as_ref())
                .and_then(|certificate| certificates::Chain::parse(&certificate.chain));
            let due = certificates::renewal(chain.as_ref(), &key).max(
                self.failed
                    .get(name)
                    .map_or(SystemTime::UNIX_EPOCH, |(_, again)| *again),
            );
            if due > SystemTime::now() {
                wake = wake.min(due);
                continue;
            }
            match self.issue(name, &key).await {
                Ok(pem) => {
                    self.failed.remove(name);
                    // A chain issued due already is ordered again no sooner than [`AGAIN`].
                    let issued = certificates::Chain::parse(&pem);
                    let next = certificates::renewal(issued.as_ref(), &key);
                    wake = wake.min(next.max(SystemTime::now() + AGAIN));
                    let certificate = Certificate {
                        name: name.clone(),
                        chain: pem,
                    };
                    let published = Topic::<Certificate>::new().set(&certificate).await;
                    match published {
                        Ok(offset) => {
                            if let Err(error) = certificates.reach(offset).await {
                                eprintln!("{}", Report::new(&error));
                            }
                        }
                        Err(error) => {
                            eprintln!("failed to publish `{name}`: {}", Report::new(&error))
                        }
                    }
                }
                Err(error) => {
                    let failures = self.failed.get(name).map_or(0, |(failures, _)| *failures);
                    let again = SystemTime::now() + backoff(failures + 1);
                    eprintln!(
                        "failed to order `{name}`: {error}; again in {:?}",
                        backoff(failures + 1)
                    );
                    self.failed.insert(name.clone(), (failures + 1, again));
                    wake = wake.min(again);
                }
            }
        }
        wake
    }

    /// Orders the certificate of `name` for `key`, with the account, which it opens first.
    async fn issue(&mut self, name: &Hostname, key: &Key) -> std::result::Result<String, String> {
        let report = |error: acme::Error| Report::new(&error).to_string();
        if self.account.is_none() {
            let directory: String =
                locket::setting(acme::DIRECTORY).map_err(|error| error.to_string())?;
            let pem: String =
                locket::setting(acme::ACCOUNT_KEY).map_err(|error| error.to_string())?;
            self.account = Some(acme::account(&directory, &pem).await.map_err(report)?);
        }
        let account = self.account.as_ref().expect("the account is open");
        acme::order(account, name, key).await.map_err(report)
    }
}

/// Returns the wait after `failures` failed orders in a row: [`FIRST`], doubled with each
/// further failure, up to [`LONGEST`].
fn backoff(failures: u32) -> Duration {
    let doubled = FIRST.saturating_mul(1 << failures.saturating_sub(1).min(16));
    doubled.min(LONGEST)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_order_waits_a_quarter_hour_doubling_to_a_day() {
        let waits = [1, 2, 3, 7, 8, 40].map(backoff);
        let minutes = |count: u64| Duration::from_secs(60 * count);
        let day = minutes(24 * 60);
        assert_eq!(
            waits,
            [
                minutes(15),
                minutes(30),
                minutes(60),
                minutes(960),
                day,
                day
            ]
        );
    }
}
