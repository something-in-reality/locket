//! The orders of the proxy: each hostname's certificate, ordered once it is due, served as soon as
//! it is issued, and stored on `locket.certificate.v1` until the database has it.
//!
//! A CA issues few certificates of one name in a week, so an issued chain is never dropped, and a
//! name is never ordered while the topic lacks its last chain. Each name is ordered and stored on its
//! own, so one that waits for the CA or the database holds up no other.

use std::collections::{BTreeMap, BTreeSet};
use std::future::pending;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder, Retryable as _};
use futures::StreamExt as _;
use futures::future::LocalBoxFuture;
use futures::stream::FuturesUnordered;
use instant_acme::Account;
use locket::Topic;
use locket::schema::certificate::Certificate;
use locket::schema::database::{Position, Table};
use locket::schema::{Error, Hostname, Report, proxy};
use tokio::sync::OnceCell;
use wasip3::sockets::ip_name_lookup::resolve_addresses;

use crate::acme;
use crate::certificates::{self, Chain, Key};

/// The longest the proxy waits before it looks at its certificates again.
pub(crate) const LOOK: Duration = Duration::from_secs(60 * 60);

/// The wait before a name that is due but resolves to no address is looked at again. A CA resolves the
/// name before it validates the challenge, so an order placed before the name's records exist fails. A
/// deploy that adds a name makes its records within seconds, and nobody reaches the name until it has
/// its certificate.
const UNRESOLVED: Duration = Duration::from_secs(5);

/// The waits after the failed orders of a name, one after each failure in a row: a minute, three
/// times as long after each further failure, up to a day. Let's Encrypt refuses a name after five
/// failed validations, and forgets one every twelve minutes.
const ORDERS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(60))
    .with_factor(3.0)
    .with_max_delay(Duration::from_secs(24 * 60 * 60))
    .without_max_times();

/// The waits between attempts to store a chain: a second, doubled with each failure up to a minute.
const STORES: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(60))
    .without_max_times();

/// The proxy's account, once it is open.
static ACCOUNT: OnceCell<Account> = OnceCell::const_new();

/// The certificates that the proxy orders and stores.
#[derive(Default)]
pub(crate) struct Orders {
    /// The orders in progress, and the storing of each issued chain.
    running: FuturesUnordered<LocalBoxFuture<'static, (Hostname, Ended)>>,
    /// The names whose order is in progress.
    ordered: BTreeSet<Hostname>,
    /// The chain of each name that was issued and that the topic, as it was last read, lacks.
    issued: BTreeMap<Hostname, Issued>,
    /// The names that are not ordered before a time.
    waiting: BTreeMap<Hostname, Waiting>,
}

/// How an order, or the storing of a chain, ended.
enum Ended {
    /// The name resolves to no address yet, and was not ordered.
    Unresolved,
    /// The CA issued the chain.
    Issued(Chain),
    /// The order failed.
    Failed(Unordered),
    /// The database has the chain, at this position.
    Stored(Position),
}

/// An issued chain.
struct Issued {
    chain: Chain,
    /// Its position in the database, once it is stored.
    stored: Option<Position>,
}

/// A name that is not ordered yet.
struct Waiting {
    /// The waits of [`ORDERS`] after its further failures.
    waits: ExponentialBackoff,
    /// When it is ordered again.
    until: SystemTime,
}

impl Orders {
    /// Returns the chain of each name: the one issued last, of the topic folded to `table` and of
    /// what it lacks yet.
    pub(crate) fn chains(&mut self, table: &Table<Certificate>) -> BTreeMap<Hostname, Chain> {
        let lacks =
            |stored: Option<Position>| stored.is_none_or(|stored| table.position() < stored);
        self.issued.retain(|_, issued| lacks(issued.stored));
        let mut chains = certificates::chains(table);
        let issued = self.issued.iter();
        chains.extend(issued.map(|(name, issued)| (name.clone(), issued.chain.clone())));
        chains
    }

    /// Orders the certificate of each of `names` that is due, of those whose chains are `chains`,
    /// and returns how long to wait before it looks again.
    pub(crate) async fn order(
        &mut self,
        names: BTreeSet<&Hostname>,
        chains: &BTreeMap<Hostname, Chain>,
    ) -> Duration {
        let now = SystemTime::now();
        let mut look = LOOK;
        for name in names {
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
            let Some(due) = self.due(name, certificates::renewal(chains.get(name), &key)) else {
                continue;
            };
            match due.duration_since(now) {
                Ok(wait) if !wait.is_zero() => look = look.min(wait),
                _ => {
                    self.ordered.insert(name.clone());
                    self.running.push(Box::pin(order(name.clone(), key)));
                }
            }
        }
        look
    }

    /// Returns when `name`, whose chain is renewed at `renewal`, is next ordered: not before the
    /// wait after its last failed order ends, and not at all, `None`, while its order is in progress
    /// or the topic lacks the chain that was issued last.
    fn due(&self, name: &Hostname, renewal: SystemTime) -> Option<SystemTime> {
        if self.ordered.contains(name) || self.issued.contains_key(name) {
            return None;
        }
        let waiting = self.waiting.get(name);
        Some(renewal.max(waiting.map_or(UNIX_EPOCH, |waiting| waiting.until)))
    }

    /// Returns once an order, or the storing of a chain, has ended. Cancel safe: what is in progress
    /// goes on with the next call.
    pub(crate) async fn ended(&mut self) {
        match self.running.next().await {
            Some((name, ended)) => self.record(name, ended, SystemTime::now()),
            None => pending().await,
        }
    }

    /// Records that an order of `name`, or the storing of its chain, ended as `ended` at `now`, and
    /// begins to store a chain that was issued. A chain that is due as it is issued counts as a
    /// failure, so that the name is not ordered again at once.
    fn record(&mut self, name: Hostname, ended: Ended, now: SystemTime) {
        self.ordered.remove(&name);
        match ended {
            Ended::Unresolved => self.waiting(&name, now).until = now + UNRESOLVED,
            Ended::Failed(error) => {
                let wait = self.fail(&name, now);
                let error = Report::new(&error);
                eprintln!("failed to order `{name}`: {error}; again in {wait:?}");
            }
            Ended::Issued(chain) => {
                if chain.renewal() > now {
                    self.waiting.remove(&name);
                } else {
                    let wait = self.fail(&name, now);
                    eprintln!("the certificate issued to `{name}` is due; again in {wait:?}");
                }
                let certificate = Certificate {
                    name: name.clone(),
                    chain: chain.pem.clone(),
                };
                self.running.push(Box::pin(store(certificate)));
                let stored = None;
                self.issued.insert(name, Issued { chain, stored });
            }
            Ended::Stored(position) => {
                if let Some(issued) = self.issued.get_mut(&name) {
                    issued.stored = Some(position);
                }
            }
        }
    }

    /// Returns the wait of `name`, a new one that ends at `now` if it has none.
    fn waiting(&mut self, name: &Hostname, now: SystemTime) -> &mut Waiting {
        self.waiting.entry(name.clone()).or_insert_with(|| Waiting {
            waits: ORDERS.build(),
            until: now,
        })
    }

    /// Has `name` wait after an order that failed at `now`, and returns for how long.
    fn fail(&mut self, name: &Hostname, now: SystemTime) -> Duration {
        let waiting = self.waiting(name, now);
        let wait = (waiting.waits.next()).expect("the waits after failed orders never end");
        waiting.until = now + wait;
        wait
    }
}

/// Orders the certificate of `name` for `key`, once the name resolves.
async fn order(name: Hostname, key: Key) -> (Hostname, Ended) {
    if !resolves(&name).await {
        return (name, Ended::Unresolved);
    }
    let issued = async {
        let account = ACCOUNT.get_or_try_init(account).await?;
        let pem = acme::order(account, &name, &key).await?;
        Chain::parse(&pem).ok_or(Unordered::Unparsed)
    };
    let ended = issued.await.map_or_else(Ended::Failed, Ended::Issued);
    (name, ended)
}

/// Stores `certificate` on its topic, again after each of [`STORES`] until the database has it.
async fn store(certificate: Certificate) -> (Hostname, Ended) {
    let topic = Topic::<Certificate>::new();
    let stored = (|| topic.set(&certificate))
        .retry(STORES)
        .sleep(locket::sleep)
        .notify(|error, wait| {
            let (name, error) = (&certificate.name, Report::new(error));
            eprintln!("failed to store the certificate of `{name}`: {error}; again in {wait:?}");
        });
    let stored = stored.await.expect("the waits between attempts never end");
    (certificate.name, Ended::Stored(stored))
}

/// Returns the proxy's account at the CA.
async fn account() -> Result<Account, Unordered> {
    let directory = locket::setting::<String>(acme::DIRECTORY)
        .map_err(|error| Unordered::Setting(acme::DIRECTORY, error))?;
    let opened = locket::key::open::open(proxy::ACCOUNT_KEY.to_owned()).await;
    let opened = opened.map_err(|error| Unordered::Item(proxy::ACCOUNT_KEY, error))?;
    let pem = opened.ok_or(Unordered::Unsealed(proxy::ACCOUNT_KEY))?;
    Ok(acme::account(&directory, &pem).await?)
}

/// Returns whether `name` resolves to an address, as a CA resolves it before it validates the
/// challenge of its order.
async fn resolves(name: &Hostname) -> bool {
    let resolved = resolve_addresses(name.as_str().to_owned()).await;
    resolved.is_ok_and(|addresses| !addresses.is_empty())
}

/// Why the proxy ordered no certificate.
#[derive(Debug, thiserror::Error)]
enum Unordered {
    /// A setting of the proxy's account is missing.
    #[error("failed to read the setting `{0}`")]
    Setting(&'static str, #[source] locket::Error),
    /// An item of the proxy's account does not open.
    #[error("failed to open the item `{0}`")]
    Item(&'static str, #[source] Error),
    /// An item of the proxy's account is not sealed to this host.
    #[error("the item `{0}` is not sealed to this host")]
    Unsealed(&'static str),
    /// The order failed.
    #[error(transparent)]
    Acme(#[from] acme::Error),
    /// The CA issued a chain whose first certificate does not parse.
    #[error("the issued chain does not parse")]
    Unparsed,
}

#[cfg(test)]
mod tests {
    use locket::schema::database::{Page, Record};
    use locket::schema::proxy::PROXY;
    use locket::schema::{Caller, Name, Placement, encode};

    use super::*;
    use crate::certificates::tests::{chain, key};

    const NAME: Hostname = Hostname::from_static("example.org");

    /// Returns the topic folded to `position`, with `chain` stored at 1.
    fn table(chain: &Chain, position: u64) -> Table<Certificate> {
        let certificate = Certificate {
            name: NAME,
            chain: chain.pem.clone(),
        };
        let record = Record {
            position: Position::from(1),
            key: Some(NAME.to_string()),
            value: Some(encode(&certificate)),
            file: None,
            by: Caller::Component(Placement {
                component: PROXY,
                host: Name::from_static("cloud"),
            }),
            time: 0,
            cause: None,
        };
        let page = Page {
            events: vec![record],
            next: Position::from(position),
            last: true,
        };
        let mut table = Table::default();
        table.fold(page, |_, error| panic!("a certificate: {error}"));
        table
    }

    #[test]
    fn a_name_waits_a_minute_after_a_failed_order_and_three_times_as_long_after_each_further_one() {
        let mut orders = Orders::default();
        let mut now = UNIX_EPOCH;
        let failures = (0..9).map(|_| {
            orders.record(NAME, Ended::Failed(Unordered::Unparsed), now);
            let due = orders.due(&NAME, UNIX_EPOCH).expect("it is ordered again");
            let wait = due.duration_since(now).expect("a wait");
            now = due;
            wait.as_secs() / 60
        });
        let day = 24 * 60;
        assert_eq!(
            failures.collect::<Vec<_>>(),
            [1, 3, 9, 27, 81, 243, 729, day, day]
        );
    }

    #[test]
    fn a_name_that_does_not_resolve_is_looked_at_again_and_counts_no_failure() {
        let mut orders = Orders::default();
        for _ in 0..3 {
            orders.record(NAME, Ended::Unresolved, UNIX_EPOCH);
            let due = orders.due(&NAME, UNIX_EPOCH);
            assert_eq!(due, Some(UNIX_EPOCH + UNRESOLVED));
        }
        let failed = orders.fail(&NAME, UNIX_EPOCH);
        assert_eq!(failed, Duration::from_secs(60));
    }

    #[test]
    fn an_issued_chain_is_served_and_its_name_not_ordered_until_the_topic_has_it() {
        let key = key();
        let (old, new) = (chain(&key, NAME.as_str(), 1), chain(&key, NAME.as_str(), 2));
        let mut orders = Orders::default();
        orders.record(NAME, Ended::Issued(new.clone()), new.not_before);
        let served = |chain: &Chain| BTreeMap::from([(NAME, chain.clone())]);
        let lacking = table(&old, 1);
        assert_eq!(orders.chains(&lacking), served(&new));
        assert_eq!(orders.due(&NAME, UNIX_EPOCH), None);
        orders.record(NAME, Ended::Stored(Position::from(2)), new.not_before);
        assert_eq!(orders.chains(&lacking), served(&new));
        assert_eq!(orders.due(&NAME, UNIX_EPOCH), None);
        assert_eq!(orders.chains(&table(&new, 2)), served(&new));
        assert_eq!(orders.due(&NAME, new.renewal()), Some(new.renewal()));
    }

    #[test]
    fn a_chain_that_is_due_as_it_is_issued_waits_as_a_failed_order_does() {
        let chain = chain(&key(), NAME.as_str(), 1);
        let mut orders = Orders::default();
        for minutes in [1, 3] {
            let now = chain.renewal();
            orders.record(NAME, Ended::Issued(chain.clone()), now);
            orders.record(NAME, Ended::Stored(Position::from(1)), now);
            orders.chains(&table(&chain, 1));
            let wait = Duration::from_secs(60 * minutes);
            assert_eq!(orders.due(&NAME, chain.renewal()), Some(now + wait));
        }
    }
}
