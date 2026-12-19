//! The component's run: the loopback services of its host, the declarations and certificates as
//! they arrive, and, on the orderer, the orders.

use std::collections::BTreeSet;
use std::future::pending;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use backon::{BackoffBuilder as _, ConstantBuilder};
use futures::StreamExt as _;
use futures::channel::mpsc::{self, UnboundedReceiver};
use futures::future::{Either, select};
use instant_acme::Account;
use locket::schema::certificate::{Certificate, Order};
use locket::schema::database::Offset;
use locket::schema::declaration::Declaration;
use locket::schema::edge::{HTTP, Table};
use locket::schema::{Error, Event, Hostname, Name, Report, Result, setting};
use locket::{Followed, Topic};

use crate::certificates::{self, Key};
use crate::egress::Tokens;
use crate::state::{self, Served};
use crate::{acme, proxy, relay};

/// The waits before the ports that could not be listened on are tried again: a minute each.
const LISTENS: ConstantBuilder = ConstantBuilder::new()
    .with_delay(Duration::from_secs(60))
    .without_max_times();

/// The soonest a certificate issued due already is ordered again.
const SOONEST: Duration = Duration::from_secs(60);

/// The longest the orderer waits before it looks at its certificates again.
const LOOK: Duration = Duration::from_secs(60 * 60);

/// The wait after the first failed order of a name.
const FIRST_FAILURE: Duration = Duration::from_secs(15 * 60);

/// The longest wait after a failed order of a name.
const LONGEST_FAILURE: Duration = Duration::from_secs(24 * 60 * 60);

/// Runs the component until it may no longer read the declarations: on a host, its loopback
/// services, the public ports where it is an edge, the certificates, and the orders where it is
/// the orderer. In the operator's kernel it only sends requests, through its exports.
///
/// Returns the error that ended it.
pub(crate) async fn run() -> Error {
    let host = match locket::optional_setting::<Name>(setting::HOST) {
        Ok(Some(host)) => host,
        Ok(None) => return pending().await,
        Err(error) => return error,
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
    let mut declarations = locket::declarations()?;
    let mut certificates = Topic::<Certificate>::new().follow().await?;
    let (wake, woken) = mpsc::unbounded();
    wit_bindgen::spawn_local(order(woken));
    let mut listening = BTreeSet::new();
    let mut declaration = declarations.next().await?.declaration.clone();
    loop {
        let table = Table::of(&declaration).unwrap_or_else(|conflict| {
            eprintln!("serving no hostname: {conflict}");
            Table::default()
        });
        let tokens = tokens(&declaration, &host).await;
        state::serve(Served {
            host: Some(host.clone()),
            declaration: declaration.clone(),
            table,
            tokens,
        });
        let served = state::served().expect("a declaration is served");
        drop(wake.unbounded_send(()));
        let mut unbound = served.edge() && !listen(&served, &mut listening);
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
                Box::pin(declarations.next()),
                select(Box::pin(certificates.changed()), Box::pin(again)),
            );
            match changed.await {
                Either::Left((newer, _)) => break newer?.declaration.clone(),
                Either::Right((Either::Left((changed, _)), _)) => changed?,
                Either::Right((Either::Right(((), _)), _)) => {
                    unbound = !listen(&served, &mut listening);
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
                eprintln!("failed to listen on port {port}: {code}");
                all = false;
            }
        }
    }
    all
}

/// Orders, on the orderer, each certificate that is due, and publishes its chain; follows the
/// certificates and the failed orders for as long as the component runs, and looks again whenever
/// `woken` yields, as it does for each declaration served.
async fn order(mut woken: UnboundedReceiver<()>) {
    let followed = async {
        let certificates = Topic::<Certificate>::new().follow().await?;
        Ok::<_, Error>((certificates, Topic::<Order>::new().follow().await?))
    };
    let (certificates, failures) = match followed.await {
        Ok(followed) => followed,
        Err(error) => {
            eprintln!("ordering no certificate: {}", Report::new(&error));
            return;
        }
    };
    let mut orders = Orders {
        account: None,
        certificates,
        failures,
    };
    loop {
        let wake = match state::served() {
            Some(served) if served.orders() => orders.order(&served).await,
            _ => SystemTime::now() + LOOK,
        };
        let wait = wake.duration_since(SystemTime::now()).unwrap_or_default();
        let later = select(Box::pin(locket::sleep(wait)), woken.next());
        let changed = select(
            Box::pin(orders.certificates.changed()),
            Box::pin(orders.failures.changed()),
        );
        let changed = async {
            match changed.await {
                Either::Left((changed, _)) | Either::Right((changed, _)) => changed,
            }
        };
        if let Either::Left((Err(error), _)) = select(Box::pin(changed), later).await {
            eprintln!("ordering no certificate: {}", Report::new(&error));
            return;
        }
    }
}

/// Returns when a name's certificate is next ordered: at `renewal`, when its chain is renewed,
/// but not before the wait after its last failed order, where `failed` is the number of its
/// orders that failed in a row and when the last was recorded. A fold of the failures recorded
/// on `locket.order.v1` gives `failed`, so an orderer that restarts keeps waiting.
fn due(renewal: SystemTime, failed: Option<(u32, SystemTime)>) -> SystemTime {
    let again = failed.map_or(UNIX_EPOCH, |(failures, at)| at + wait(failures));
    renewal.max(again)
}

/// Returns the wait after the failed order of a name that is its `failures`th in a row: a quarter
/// of an hour, doubled with each further failure, up to a day. That is at most three failures of
/// a name in an hour, within Let's Encrypt's limit of five failed validations.
fn wait(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(u32::BITS - 1);
    FIRST_FAILURE
        .saturating_mul(1 << doublings)
        .min(LONGEST_FAILURE)
}

/// The orderer's account, the certificates, and the failed orders on `locket.order.v1`.
struct Orders {
    account: Option<Account>,
    certificates: Followed<Certificate>,
    failures: Followed<Order>,
}

impl Orders {
    /// Orders each certificate of `served`'s table that is due and not waiting after a failure,
    /// publishes its chain, and records each failure. Returns when the next one is due.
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
            let failed = self.failures.table().get(name.as_str()).and_then(|record| {
                let failures = record.value.as_ref()?.failures;
                Some((failures, UNIX_EPOCH + Duration::from_millis(record.time)))
            });
            let due = due(certificates::renewal(chain.as_ref(), &key), failed);
            if due > SystemTime::now() {
                wake = wake.min(due);
                continue;
            }
            match self.issue(name, &key).await {
                Ok(pem) => {
                    let issued = certificates::Chain::parse(&pem);
                    let next = certificates::renewal(issued.as_ref(), &key);
                    wake = wake.min(next.max(SystemTime::now() + SOONEST));
                    let certificate = Certificate {
                        name: name.clone(),
                        chain: pem,
                    };
                    let published = Topic::<Certificate>::new().set(&certificate).await;
                    reach(&mut self.certificates, published).await;
                    if failed.is_some() {
                        let removed = Topic::<Order>::new().delete(name).await;
                        reach(&mut self.failures, removed).await;
                    }
                }
                Err(error) => {
                    let failures = failed.map_or(1, |(failures, _)| failures.saturating_add(1));
                    let wait = wait(failures);
                    let error = Report::new(&error);
                    eprintln!("failed to order `{name}`: {error}; again in {wait:?}");
                    wake = wake.min(SystemTime::now() + wait);
                    let order = Order {
                        name: name.clone(),
                        failures,
                    };
                    let recorded = Topic::<Order>::new().set(&order).await;
                    reach(&mut self.failures, recorded).await;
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
            let opened = locket::identity::open(acme::ACCOUNT_KEY.to_owned()).await;
            let opened = opened.map_err(|error| Unordered::Item(acme::ACCOUNT_KEY, error))?;
            let pem = opened.ok_or(Unordered::Unsealed(acme::ACCOUNT_KEY))?;
            self.account = Some(acme::account(&directory, &pem).await?);
        }
        let account = self.account.as_ref().expect("the account is open");
        Ok(acme::order(account, name, key).await?)
    }
}

/// Waits until `followed` has read `appended`, the offset of an event the orderer appended, or
/// reports why it was not appended or read.
async fn reach<E: Event>(followed: &mut Followed<E>, appended: Result<Offset>) {
    let reached = match appended {
        Ok(offset) => followed.reach(offset).await,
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
    Setting(&'static str, #[source] Error),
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
        assert_eq!(due(at(0), Some((1, at(100)))), at(115));
        assert_eq!(due(at(0), Some((3, at(100)))), at(160));
    }

    #[test]
    fn a_renewal_after_the_wait_of_a_failed_order_is_due_at_the_renewal() {
        assert_eq!(due(at(200), Some((1, at(100)))), at(200));
    }

    #[test]
    fn a_failed_order_waits_a_quarter_hour_doubling_to_a_day() {
        let waits = [1, 2, 3, 7, 8, 40].map(wait);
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
