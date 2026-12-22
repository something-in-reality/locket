//! The component's run: the loopback services of its host, the declarations and certificates as
//! they arrive, and, on the orderer, the orders.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::future::pending;
use std::pin::pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use backon::{BackoffBuilder as _, ConstantBuilder, ExponentialBackoff, ExponentialBuilder};
use futures::StreamExt as _;
use futures::channel::mpsc::{self, Receiver, Sender};
use futures::future::{Either, select};
use instant_acme::Account;
use locket::schema::certificate::Certificate;
use locket::schema::database::Position;
use locket::schema::declaration::Declaration;
use locket::schema::edge::{self, HTTP, Table};
use locket::schema::{Error, Event, Hostname, Name, Report, Result, setting};
use locket::{Followed, Topic};
use wasip3::sockets::ip_name_lookup::resolve_addresses;

use crate::certificates::{self, Key};
use crate::egress::Tokens;
use crate::state::{self, Served};
use crate::{acme, proxy, relay};

/// The waits before the ports that could not be listened on are tried again: a minute each.
const LISTENS: ConstantBuilder = ConstantBuilder::new()
    .with_delay(Duration::from_secs(60))
    .without_max_times();

/// The invariant of following the declarations: their stream never ends.
const ENDLESS: &str = "the declarations never end";

/// The soonest a certificate issued due already is ordered again.
const SOONEST: Duration = Duration::from_secs(60);

/// The longest the orderer waits before it looks at its certificates again.
const LOOK: Duration = Duration::from_secs(60 * 60);

/// The wait before the orderer looks again at a name that is due but resolves to no address: a
/// minute. A CA resolves the name before it validates the challenge, so an order placed before the
/// name's records exist fails.
const UNRESOLVED: Duration = Duration::from_secs(60);

/// The waits after the failed orders of a name, one after each failure in a row: a quarter of an
/// hour, doubled with each further failure, up to a day.
const ORDERS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(15 * 60))
    .with_max_delay(Duration::from_secs(24 * 60 * 60))
    .without_max_times();

/// Runs the component until it may no longer read the declarations: on a host, its loopback
/// services, the public ports where it is an edge, the certificates, and the orders where it is
/// the orderer. In the operator's kernel it only sends requests, through its exports.
///
/// Returns the error that ended it: the serving's or the orders', each of which follows the
/// certificates, so that the kernel restarts the component and both follow them again.
pub(crate) async fn run() -> Error {
    let host = match locket::optional_setting::<Name>(setting::HOST) {
        Ok(Some(host)) => host,
        Ok(None) => return pending().await,
        Err(error) => return error.into(),
    };
    wit_bindgen::spawn_local(loopback());
    let (wake, woken) = mpsc::channel(0);
    let ended = match select(pin!(serve(host, wake)), pin!(order(woken))).await {
        Either::Left((ended, _)) | Either::Right((ended, _)) => ended,
    };
    match ended {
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
/// each of [`LISTENS`] while a port is held, as by the instance this one replaces.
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
    let mut listens = LISTENS.build();
    while !listen(&ports, &mut listening) {
        let wait = listens.next().expect("the waits between listens never end");
        locket::sleep(wait).await;
    }
}

/// Serves each declaration and certificate as it arrives, as `host`, and wakes `wake` as it
/// serves each declaration: a channel that holds one wake, which covers every declaration served
/// before it is taken.
///
/// # Errors
///
/// Returns the error of the declarations or the certificates that ends it.
async fn serve(host: Name, mut wake: Sender<()>) -> Result<Infallible> {
    let mut declarations = locket::declarations()?;
    let mut certificates = Topic::<Certificate>::new().follow().await?;
    let mut listening = BTreeSet::new();
    let mut declaration = (declarations.next().await.expect(ENDLESS)?)
        .declaration
        .clone();
    loop {
        let table = Table::of(&declaration).unwrap_or_else(|conflict| {
            eprintln!("serving no hostname: {conflict}");
            Table::default()
        });
        let tokens = tokens(&declaration, &host).await;
        state::serve(Served {
            host: host.clone(),
            declaration: declaration.clone(),
            table,
            tokens,
        });
        let served = state::served().expect("a declaration is served");
        // A full channel holds a wake already, and `order`, which holds the receiver, runs for as
        // long as this does.
        drop(wake.try_send(()));
        let ports = public(&served);
        let mut unbound = !listen(&ports, &mut listening);
        let mut listens = LISTENS.build();
        declaration = loop {
            certificates::apply(&served, certificates.table()).await;
            let wait = if unbound { listens.next() } else { None };
            let again = async move {
                match wait {
                    Some(wait) => locket::sleep(wait).await,
                    None => pending().await,
                }
            };
            let changed = select(
                declarations.next(),
                select(Box::pin(certificates.changed()), Box::pin(again)),
            );
            match changed.await {
                Either::Left((newer, _)) => break newer.expect(ENDLESS)?.declaration.clone(),
                Either::Right((Either::Left((changed, _)), _)) => changed?,
                Either::Right((Either::Right(((), _)), _)) => {
                    unbound = !listen(&ports, &mut listening);
                }
            }
        };
    }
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
/// on an edge, port 80 and each port of the table; elsewhere, none.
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
/// tried again after a wait ([`LISTENS`]). A public port, once listened on, is kept: the table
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

/// Orders, on the orderer, each certificate that is due, and publishes its chain; follows the
/// certificates for as long as the component runs, and looks again whenever `woken` yields, as it
/// does for each declaration served.
///
/// # Errors
///
/// Returns the error of the certificates that ends it.
async fn order(mut woken: Receiver<()>) -> Result<Infallible> {
    let mut orders = Orders {
        account: None,
        certificates: Topic::<Certificate>::new().follow().await?,
        failed: BTreeMap::new(),
    };
    loop {
        let wake = match state::served() {
            Some(served) if served.orders() => orders.order(&served).await,
            _ => SystemTime::now() + LOOK,
        };
        let wait = wake.duration_since(SystemTime::now()).unwrap_or_default();
        let later = select(Box::pin(locket::sleep(wait)), woken.next());
        let changed = Box::pin(orders.certificates.changed());
        if let Either::Left((Err(error), _)) = select(changed, later).await {
            return Err(error);
        }
    }
}

/// Returns when a name's certificate is next ordered: at `renewal`, when its chain is renewed,
/// but not before `again`, the end of the wait after its last failed order, if it has one.
fn due(renewal: SystemTime, again: Option<SystemTime>) -> SystemTime {
    renewal.max(again.unwrap_or(UNIX_EPOCH))
}

/// The orderer's account, the certificates, and each name whose last order failed.
struct Orders {
    account: Option<Account>,
    certificates: Followed<Certificate>,
    /// Each name whose last order failed: the waits of [`ORDERS`] after its further failures,
    /// and when it is ordered again.
    failed: BTreeMap<Hostname, (ExponentialBackoff, SystemTime)>,
}

impl Orders {
    /// Orders each certificate of `served`'s table that is due, not waiting after a failure, and
    /// whose name resolves, and publishes its chain. A name that resolves to no address, such as
    /// one whose records a deploy writes once the hosts have the declaration, is not ordered: it is
    /// looked at again after [`UNRESOLVED`], and its wait after failed orders is unchanged.
    /// Returns when the next one is due.
    async fn order(&mut self, served: &Served) -> SystemTime {
        let mut wake = SystemTime::now() + LOOK;
        for name in served.table.names() {
            let key = match Key::of(name).await {
                Ok(Some(key)) => key,
                Ok(None) => {
                    eprintln!("no key for the certificate of `{name}`");
                    continue;
                }
                Err(error) => {
                    eprintln!("the key of `{name}` is not used: {}", Report::new(&error));
                    continue;
                }
            };
            let chain = (self.certificates.table().get(name.as_str()))
                .and_then(|record| record.value.as_ref())
                .and_then(|certificate| certificates::Chain::parse(&certificate.chain));
            let again = self.failed.get(name).map(|(_, again)| *again);
            let due = due(certificates::renewal(chain.as_ref(), &key), again);
            if due > SystemTime::now() {
                wake = wake.min(due);
                continue;
            }
            if !resolves(name).await {
                wake = wake.min(SystemTime::now() + UNRESOLVED);
                continue;
            }
            match self.issue(name, &key).await {
                Ok(pem) => {
                    self.failed.remove(name);
                    let issued = certificates::Chain::parse(&pem);
                    let next = certificates::renewal(issued.as_ref(), &key);
                    wake = wake.min(next.max(SystemTime::now() + SOONEST));
                    let certificate = Certificate {
                        name: name.clone(),
                        chain: pem,
                    };
                    let published = Topic::<Certificate>::new().set(&certificate).await;
                    reach(&mut self.certificates, published).await;
                }
                Err(error) => {
                    let mut waits = match self.failed.remove(name) {
                        Some((waits, _)) => waits,
                        None => ORDERS.build(),
                    };
                    let wait = waits
                        .next()
                        .expect("the waits after failed orders never end");
                    let again = SystemTime::now() + wait;
                    let error = Report::new(&error);
                    eprintln!("failed to order `{name}`: {error}; again in {wait:?}");
                    self.failed.insert(name.clone(), (waits, again));
                    wake = wake.min(again);
                }
            }
        }
        wake
    }

    /// Orders the certificate of `name` for `key`, with the account, which it opens first.
    async fn issue(
        &mut self,
        name: &Hostname,
        key: &Key,
    ) -> std::result::Result<String, Unordered> {
        if self.account.is_none() {
            let directory = locket::setting::<String>(acme::DIRECTORY)
                .map_err(|error| Unordered::Setting(acme::DIRECTORY, error))?;
            let opened = locket::key::open::open(edge::ACCOUNT_KEY.to_owned()).await;
            let opened = opened.map_err(|error| Unordered::Item(edge::ACCOUNT_KEY, error))?;
            let pem = opened.ok_or(Unordered::Unsealed(edge::ACCOUNT_KEY))?;
            self.account = Some(acme::account(&directory, &pem).await?);
        }
        let account = self.account.as_ref().expect("the account is open");
        Ok(acme::order(account, name, key).await?)
    }
}

/// Returns whether `name` resolves to an address, as a CA resolves it before it validates the
/// challenge of its order.
async fn resolves(name: &Hostname) -> bool {
    let resolved = resolve_addresses(name.as_str().to_owned()).await;
    resolved.is_ok_and(|addresses| !addresses.is_empty())
}

/// Waits until `followed` has read `appended`, the position of an event the orderer appended, or
/// reports why it was not appended or read.
async fn reach<E: Event>(followed: &mut Followed<E>, appended: Result<Position>) {
    let reached = match appended {
        Ok(position) => followed.reach(position).await,
        Err(error) => Err(error),
    };
    if let Err(error) = reached {
        eprintln!(
            "failed to publish to `{}`: {}",
            E::TOPIC,
            Report::new(&error)
        );
    }
}

/// Why the orderer ordered no certificate.
#[derive(Debug, thiserror::Error)]
enum Unordered {
    /// A setting of the orderer's account is missing.
    #[error("failed to read the setting `{0}`")]
    Setting(&'static str, #[source] locket::Error),
    /// An item of the orderer's account does not open.
    #[error("failed to open the item `{0}`")]
    Item(&'static str, #[source] Error),
    /// An item of the orderer's account is not sealed to this host.
    #[error("the item `{0}` is not sealed to this host")]
    Unsealed(&'static str),
    /// The order failed.
    #[error(transparent)]
    Acme(#[from] acme::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the time `minutes` minutes after the epoch.
    fn at(minutes: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(60 * minutes)
    }

    #[test]
    fn a_name_with_no_failed_order_is_due_at_its_renewal() {
        assert_eq!(due(at(100), None), at(100));
    }

    #[test]
    fn a_name_whose_order_failed_is_due_once_the_wait_after_the_failure_passes() {
        assert_eq!(due(at(0), Some(at(115))), at(115));
    }

    #[test]
    fn a_renewal_after_the_wait_of_a_failed_order_is_due_at_the_renewal() {
        assert_eq!(due(at(200), Some(at(115))), at(200));
    }

    #[test]
    fn a_failed_order_waits_a_quarter_hour_doubling_to_a_day() {
        let waits: Vec<Duration> = ORDERS.build().take(40).collect();
        let waits = [1, 2, 3, 7, 8, 40].map(|failures| waits[failures - 1]);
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
