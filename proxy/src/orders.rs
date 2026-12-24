//! The orders of the proxy: each hostname's certificate, ordered once it is due, served as soon as it is
//! issued, and stored until the database has it.
//!
//! A CA issues few certificates of one name in a week, so an issued chain is never dropped, and a name is
//! never ordered while the topic lacks its last chain. Each name is ordered and stored on its own, so one
//! that waits for the CA or the database holds up no other.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use backon::{BackoffBuilder as _, ExponentialBuilder, Retryable as _};
use instant_acme::Account;
use locket::schema::certificate::Certificate;
use locket::schema::database::{Pages, Position, Start};
use locket::schema::{self, Event as _, Hostname, Path, Report, proxy};
use locket::{Database, Topic};
use seal::Recipients;
use tokio::sync::{OnceCell, watch};
use wasip3::sockets::ip_name_lookup::resolve_addresses;

use crate::certificates::{self, Chain, Issued, Key, Unkeyed};
use crate::{acme, state};

/// The longest that the proxy waits before it looks at its certificates again.
pub(crate) const LOOK: Duration = Duration::from_secs(60 * 60);

/// The wait before a name that is due but does not resolve is looked at again. A CA resolves a name before
/// it validates the challenge, and a deploy that adds a name makes its records within seconds.
const UNRESOLVED: Duration = Duration::from_secs(5);

/// The waits after the failed orders of a name. Let's Encrypt refuses a name after five failed validations,
/// and forgets one every twelve minutes.
const ORDERS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(60))
    .with_factor(3.0)
    .with_max_delay(Duration::from_secs(24 * 60 * 60))
    .without_max_times();

/// The waits between attempts to store a chain.
const STORES: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(1))
    .with_max_delay(Duration::from_secs(60))
    .without_max_times();

/// The name by which the key of the ACME account is derived.
const ACCOUNT_KEY: &str = "acme";

static ACCOUNT: OnceCell<Account> = OnceCell::const_new();

/// The orders of the proxy, a task for each name it has served.
#[derive(Default)]
pub(crate) struct Orders {
    known: watch::Sender<Known>,
    issued: watch::Sender<BTreeMap<Hostname, Issued>>,
    kept: BTreeSet<Hostname>,
}

/// What the orders follow: the names whose certificates the proxy orders, and the certificates of the
/// topic as it is folded to `position`.
#[derive(Default)]
pub(crate) struct Known {
    pub(crate) names: BTreeSet<Hostname>,
    pub(crate) issued: BTreeMap<Hostname, Issued>,
    pub(crate) position: Position,
}

impl Orders {
    /// Has each name of `known` ordered whenever its certificate is due.
    pub(crate) fn order(&mut self, known: Known) {
        for name in &known.names {
            if self.kept.insert(name.clone()) {
                let (known, issued) = (self.known.subscribe(), self.issued.clone());
                wit_bindgen::spawn_local(keep(name.clone(), known, issued));
            }
        }
        self.known.send_replace(known);
    }

    /// Returns a receiver of each certificate that was issued and that the topic, as it was last read, lacks.
    pub(crate) fn issued(&self) -> watch::Receiver<BTreeMap<Hostname, Issued>> {
        self.issued.subscribe()
    }
}

/// Keeps the certificate of `name`: orders it once it is due and the database has no newer one, seals its
/// key again once others are to read it, and shares it through `issued` until the topic has it. A chain
/// that is due as it is issued counts as a failure, so that the name is not ordered again at once.
async fn keep(
    name: Hostname,
    mut known: watch::Receiver<Known>,
    issued: watch::Sender<BTreeMap<Hostname, Issued>>,
) {
    let mut waits = ORDERS.build();
    loop {
        let Some(key) = due(&name, &mut known).await else {
            return;
        };
        if !resolves(&name).await {
            locket::sleep(UNRESOLVED).await;
            continue;
        }
        let ordered = async {
            let held = held(&name).await.filter(|(held, _)| {
                certificates::renewal(Some(&held.chain), &key) > SystemTime::now()
            });
            let readers = readers(&name);
            let (certificate, held) = match held {
                Some((held, position)) if held.is_for(&readers) => (held, Some(position)),
                Some((held, _)) => (sealed(held.chain, &key, &readers)?, None),
                None => (sealed(order(&name, &key).await?, &key, &readers)?, None),
            };
            let renewal = certificate.chain.renewal();
            let event = certificate.event(&name);
            issued.send_modify(|issued| drop(issued.insert(name.clone(), certificate)));
            let stored = match held {
                Some(position) => position,
                None => store(&event).await,
            };
            drop(known.wait_for(|known| known.position >= stored).await);
            issued.send_modify(|issued| drop(issued.remove(&name)));
            if renewal > SystemTime::now() {
                Ok(())
            } else {
                Err(Unordered::Due)
            }
        };
        match ordered.await {
            Ok(()) => waits = ORDERS.build(),
            Err(error) => {
                let wait = waits
                    .next()
                    .expect("the waits after failed orders never end");
                let error = Report::new(&error);
                eprintln!("failed to order `{name}`: {error}; again in {wait:?}");
                locket::sleep(wait).await;
            }
        }
    }
}

/// Returns the key of `name` once `known` has the name and its certificate is due or its key sealed to
/// others than its readers, or `None` once nobody sends what is known.
async fn due(name: &Hostname, known: &mut watch::Receiver<Known>) -> Option<Key> {
    loop {
        let issued = {
            let known = known.borrow_and_update();
            let issued = || known.issued.get(name).cloned();
            known.names.contains(name).then(issued)
        };
        let mut wait = LOOK;
        if let Some(issued) = issued {
            match Key::of(name).await {
                Ok(key) => {
                    let issued = issued.filter(|issued| issued.is_for(&readers(name)));
                    let chain = issued.as_ref().map(|issued| &issued.chain);
                    let renewal = certificates::renewal(chain, &key);
                    match renewal.duration_since(SystemTime::now()) {
                        Ok(left) if !left.is_zero() => wait = wait.min(left),
                        _ => return Some(key),
                    }
                }
                Err(error) => {
                    let error = Report::new(&error);
                    eprintln!("no key for the certificate of `{name}`: {error}");
                }
            }
        }
        tokio::select! {
            biased;
            changed = known.changed() => changed.ok()?,
            () = locket::sleep(wait) => {}
        }
    }
}

async fn order(name: &Hostname, key: &Key) -> Result<Chain, Unordered> {
    let account = ACCOUNT.get_or_try_init(account).await?;
    let pem = acme::order(account, name, key).await?;
    Chain::parse(&pem).ok_or(Unordered::Unparsed)
}

/// Returns who is to read the key of `name`.
fn readers(name: &Hostname) -> BTreeSet<Path> {
    let served = state::served();
    served.map_or_else(BTreeSet::new, |served| {
        proxy::readers(&served.declaration, name)
    })
}

/// Returns the certificate of `chain`, whose key `key` is sealed to `readers`.
fn sealed(chain: Chain, key: &Key, readers: &BTreeSet<Path>) -> Result<Issued, seal::Error> {
    let served = state::served().expect("a name is served before it is ordered");
    let hosts = served.declaration.hosts.iter();
    let hosts = hosts.map(|(name, host)| (name, &host.recipient));
    let recipients = Recipients::read(&served.declaration.recipient, hosts)?;
    Issued::seal(chain, key, readers, &recipients)
}

/// Returns the newest certificate of `name` that the database itself has, and its position, once it
/// answers.
async fn held(name: &Hostname) -> Option<(Issued, Position)> {
    let read = async || {
        let key = Some(name.to_string());
        let mut pages = Pages::new(Database, Certificate::TOPIC, key, Start::All);
        pages.held().await
    };
    let read = read.retry(STORES).sleep(locket::sleep);
    let read = read.notify(|error, wait| {
        let error = Report::new(error);
        eprintln!("failed to read the certificate of `{name}`: {error}; again in {wait:?}");
    });
    let events = read.await.expect("the waits between attempts never end");
    let newest = events.into_iter().next_back()?;
    let certificate: Certificate = schema::decode(&newest.value?).ok()?;
    Some((Issued::parse(&certificate)?, newest.position))
}

/// Stores `certificate` on its topic, again until the database has it, and returns its position.
async fn store(certificate: &Certificate) -> Position {
    let topic = Topic::<Certificate>::new();
    let stored = (|| topic.set(certificate))
        .retry(STORES)
        .sleep(locket::sleep)
        .notify(|error, wait| {
            let (name, error) = (&certificate.name, Report::new(error));
            eprintln!("failed to store the certificate of `{name}`: {error}; again in {wait:?}");
        });
    stored.await.expect("the waits between attempts never end")
}

async fn account() -> Result<Account, Unordered> {
    let directory = locket::setting::<String>(acme::DIRECTORY)
        .map_err(|error| Unordered::Setting(acme::DIRECTORY, error))?;
    let key = Key::derive(ACCOUNT_KEY).await?;
    Ok(acme::account(&directory, key.pem.as_bytes()).await?)
}

async fn resolves(name: &Hostname) -> bool {
    let resolved = resolve_addresses(name.as_str().to_owned()).await;
    resolved.is_ok_and(|addresses| !addresses.is_empty())
}

#[derive(Debug, thiserror::Error)]
enum Unordered {
    #[error("failed to read the setting `{0}`")]
    Setting(&'static str, #[source] locket::Error),
    #[error("no key of the ACME account")]
    Unkeyed(#[from] Unkeyed),
    #[error("failed to seal the key")]
    Unsealed(#[from] seal::Error),
    #[error(transparent)]
    Acme(#[from] acme::Error),
    #[error("the issued chain does not parse")]
    Unparsed,
    #[error("the issued chain is due already")]
    Due,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_waits_a_minute_after_a_failed_order_and_three_times_as_long_after_each_further_one() {
        let waits = ORDERS.build().take(9);
        let minutes: Vec<_> = waits.map(|wait| wait.as_secs() / 60).collect();
        let day = 24 * 60;
        assert_eq!(minutes, [1, 3, 9, 27, 81, 243, 729, day, day]);
    }
}
