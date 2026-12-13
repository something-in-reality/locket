//! The edge's next actions, computed as a pure function of the declaration, the folded
//! certificates and orders topics, the edge's host and the time.
//!
//! The edge serves its own certificate for each name it serves, and removes its certificate for
//! each name it no longer serves. It orders a certificate for a name it has no certificate for,
//! or whose certificate has a third of its validity left, once no order claims the name. An order
//! claims its name from the log time of its newest event: for [`LEASE`] while in flight, and for
//! [`wait`] of its attempt after it failed; [`due`] of its attempt decides whether it is taken
//! again. An order whose author is not an edge of the declaration claims nothing, and its
//! challenge is not answered. Every edge responds to the challenge of each order that claims a
//! name it serves.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use locket::schema::certificate::{Certificate, Key, Order, OrderStage};
use locket::schema::declaration::Declaration;
use locket::schema::log::{Record, Table, When};
use locket::schema::nix::{Due, due};
use locket::schema::{Event as _, Hostname, Name};

/// How long an order in flight claims its name, from the log time of its newest event.
pub(crate) const LEASE: Duration = Duration::from_secs(15 * 60);

/// How long an edge allows an order to run before recording it as failed. It is less than
/// [`LEASE`], so the failure is recorded while the order still claims its name.
pub(crate) const ORDERING: Duration = Duration::from_secs(10 * 60);

/// How long the first failed order for a name claims it; each consecutive failure after that
/// doubles the time, up to [`LONGEST`].
const FIRST: Duration = Duration::from_secs(15 * 60);

/// The longest time a failed order claims its name.
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);

/// The edge's next actions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The chain of each name for which the edge serves its own certificate.
    pub(crate) serve: BTreeMap<Hostname, String>,
    /// The challenge digest of each name whose challenge the edge responds to.
    pub(crate) answer: BTreeMap<Hostname, [u8; 32]>,
    /// The order for each name the edge takes: the event to append, and the condition under
    /// which to append it.
    pub(crate) take: Vec<(Order, When)>,
    /// The edge's certificates for names it no longer serves.
    pub(crate) remove: Vec<Key>,
    /// The time at which a decision changes with no other input, in milliseconds since the Unix
    /// epoch.
    pub(crate) wake: Option<u64>,
}

/// Returns the plan of the edge on `host` at `now`, in milliseconds since the Unix epoch, given
/// that it serves `names` as configured by `declaration`, and given the topics as folded into
/// `certificates` and `orders`.
pub(crate) fn plan(
    declaration: &Declaration,
    names: &BTreeSet<Hostname>,
    host: &Name,
    certificates: &Table<Certificate>,
    orders: &Table<Order>,
    now: u64,
) -> Plan {
    let mut plan = Plan::default();
    let own = certificates
        .iter()
        .filter_map(|(_, held)| held.value.as_ref());
    for certificate in own.filter(|certificate| certificate.host == *host) {
        if names.contains(&certificate.name) {
            plan.serve
                .insert(certificate.name.clone(), certificate.chain.clone());
        } else {
            plan.remove.push(certificate.key());
        }
    }
    let mut wake = |at: u64| plan.wake = Some(plan.wake.map_or(at, |wake| wake.min(at)));
    for name in names {
        let held = orders.get(name.as_str());
        let order = held.filter(|held| edges(declaration, held));
        let holding = order.and_then(|held| holds(held, now));
        if let Some((order, until)) = holding {
            wake(until);
            if let OrderStage::Challenged { digest } = order.stage {
                plan.answer.insert(name.clone(), digest);
            }
        }
        let renewal = plan.serve.get(name).and_then(|chain| renewal(chain));
        if let Some(renewal) = renewal.filter(|renewal| *renewal > now) {
            wake(renewal);
            continue;
        }
        if holding.is_some() {
            continue;
        }
        let attempt = order
            .and_then(|held| held.value.as_ref())
            .map_or(1, Order::next);
        plan.take.push((
            Order {
                name: name.clone(),
                attempt,
                stage: OrderStage::Ordering,
            },
            orders.when(name.as_str()),
        ));
    }
    plan
}

/// Returns whether the author of `held` is a component on an edge of `declaration`.
fn edges(declaration: &Declaration, held: &Record<Order>) -> bool {
    let author = held.author.placement();
    author.is_some_and(|author| declaration.edges.contains(&author.host))
}

/// Returns the order in `held` and the time its claim on its name ends, if it claims the name at
/// `now`.
fn holds(held: &Record<Order>, now: u64) -> Option<(&Order, u64)> {
    let order = held.value.as_ref()?;
    let held_for = match &order.stage {
        OrderStage::Ordering | OrderStage::Challenged { .. } => LEASE,
        OrderStage::Done(Ok(())) => Duration::ZERO,
        OrderStage::Done(Err(_)) => wait(order.attempt),
    };
    let until = held.time.saturating_add(milliseconds(held_for));
    let current = if now < until {
        order.attempt
    } else {
        order.attempt + 1
    };
    match due(current, Some(order.attempt())) {
        Due::Begin => None,
        Due::Resume | Due::Done => Some((order, until)),
    }
}

/// Returns how long a failed order at `attempt` claims its name: [`FIRST`], doubled for each
/// attempt after the first, up to [`LONGEST`].
fn wait(attempt: u64) -> Duration {
    let doublings = u32::try_from(attempt.saturating_sub(1)).unwrap_or(u32::MAX);
    let factor = 1u32.checked_shl(doublings).unwrap_or(u32::MAX);
    FIRST.saturating_mul(factor).min(LONGEST)
}

/// Returns `duration` in milliseconds.
fn milliseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Returns the time at which the first certificate in `chain` has a third of its validity left,
/// in milliseconds since the Unix epoch, or `None` if it is not a PEM certificate.
fn renewal(chain: &str) -> Option<u64> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(chain.as_bytes()).ok()?;
    let certificate = pem.parse_x509().ok()?;
    let validity = certificate.validity();
    let from = u64::try_from(validity.not_before.timestamp()).ok()?;
    let to = u64::try_from(validity.not_after.timestamp()).ok()?;
    let renewal = to.checked_sub(to.saturating_sub(from) / 3)?;
    renewal.checked_mul(1000)
}

#[cfg(test)]
mod tests {
    use locket::schema::certificate::OrderError;
    use locket::schema::log::{Item, Offset};
    use locket::schema::test::{CLOUD, GUEST, HOSTNAME, declaration};
    use locket::schema::{Event, Placement, Principal, Retention};

    use super::*;

    /// The current time in the tests: the start of 2026-01-01, in milliseconds.
    const NOW: u64 = 1_767_225_600_000;

    /// A minute, in milliseconds.
    const MINUTE: u64 = 60_000;

    /// Returns the canonical declaration with `cloud` and `guest` both edges.
    fn edged() -> Declaration {
        Declaration {
            edges: vec![CLOUD, GUEST],
            ..declaration()
        }
    }

    /// Returns `reverse-proxy` on `host`.
    fn edge(host: &Name) -> Principal {
        Principal::Component(Placement {
            component: Name::from_static("reverse-proxy"),
            host: host.clone(),
        })
    }

    /// Returns a table of `events`, each with the given offset, author and time.
    fn table<E: Event>(events: &[(u64, Principal, u64, E)]) -> Table<E>
    where
        E::Key: std::fmt::Display,
    {
        let mut table = Table::default();
        for (offset, author, time, event) in events {
            let record = Record {
                topic: E::TOPIC,
                offset: Offset::from(*offset),
                key: event.key().to_string(),
                value: Some(locket::schema::encode(event)),
                author: author.clone(),
                time: *time,
            };
            table.apply(Item::Event(record)).expect("an `E`");
        }
        table
    }

    /// A calendar date: year, month and day.
    type Day = (i32, u8, u8);

    /// Returns a chain of one certificate for [`HOSTNAME`], valid from the start of `from` to the
    /// start of `to`.
    fn chain(from: Day, to: Day) -> String {
        let mut params = rcgen::CertificateParams::new(vec![HOSTNAME.to_string()]).expect("a name");
        params.not_before = rcgen::date_time_ymd(from.0, from.1, from.2);
        params.not_after = rcgen::date_time_ymd(to.0, to.1, to.2);
        let key = rcgen::KeyPair::generate().expect("a key");
        params.self_signed(&key).expect("signed").pem()
    }

    /// Returns a certificate of `host` for [`HOSTNAME`], valid from `from` to `to`.
    fn certificate(host: &Name, from: Day, to: Day) -> Certificate {
        Certificate {
            host: host.clone(),
            name: HOSTNAME,
            chain: chain(from, to),
        }
    }

    /// Returns an order for [`HOSTNAME`] at `attempt` and `stage`.
    fn order(attempt: u64, stage: OrderStage) -> Order {
        Order {
            name: HOSTNAME,
            attempt,
            stage,
        }
    }

    /// Returns the plan at `now` of the edge on `host`, which serves [`HOSTNAME`].
    fn planned(
        host: &Name,
        certificates: &Table<Certificate>,
        orders: &Table<Order>,
        now: u64,
    ) -> Plan {
        let names = BTreeSet::from([HOSTNAME]);
        plan(&edged(), &names, host, certificates, orders, now)
    }

    /// The challenge digest used in the tests.
    const DIGEST: [u8; 32] = [7; 32];

    #[test]
    fn two_edges_and_one_name_only_one_orders() {
        let (none, unordered) = (Table::default(), Table::default());
        let first = planned(&CLOUD, &none, &unordered, NOW);
        let second = planned(&GUEST, &none, &unordered, NOW);
        let ordering = order(1, OrderStage::Ordering);
        assert_eq!(first.take, [(ordering.clone(), When::Absent)]);
        assert_eq!(second.take, first.take);
        let taken = table(&[(4, edge(&CLOUD), NOW, ordering)]);
        let after = planned(&GUEST, &none, &taken, NOW + MINUTE);
        assert_eq!(after.take, []);
        assert_eq!(after.wake, Some(NOW + milliseconds(LEASE)));
    }

    #[test]
    fn every_edge_answers_the_challenge_of_an_order_in_flight() {
        let challenged = order(1, OrderStage::Challenged { digest: DIGEST });
        let orders = table(&[(4, edge(&CLOUD), NOW, challenged)]);
        let none = Table::default();
        for host in [CLOUD, GUEST] {
            let planned = planned(&host, &none, &orders, NOW + MINUTE);
            assert_eq!(planned.answer, BTreeMap::from([(HOSTNAME, DIGEST)]));
        }
    }

    #[test]
    fn an_order_by_no_edge_holds_nothing_and_is_not_answered() {
        let challenged = order(1, OrderStage::Challenged { digest: DIGEST });
        let laptop = edge(&Name::from_static("laptop"));
        for author in [laptop, Principal::Operator] {
            let orders = table(&[(4, author, NOW, challenged.clone())]);
            let planned = planned(&CLOUD, &Table::default(), &orders, NOW);
            assert_eq!(planned.answer, BTreeMap::new());
            let at = When::At(Offset::from(4));
            assert_eq!(planned.take, [(order(1, OrderStage::Ordering), at)]);
        }
    }

    #[test]
    fn a_lease_that_ended_is_taken_by_another() {
        let challenged = order(1, OrderStage::Challenged { digest: DIGEST });
        let orders = table(&[(4, edge(&CLOUD), NOW, challenged)]);
        let ended = NOW + milliseconds(LEASE);
        let planned = planned(&GUEST, &Table::default(), &orders, ended);
        let at = When::At(Offset::from(4));
        assert_eq!(planned.take, [(order(2, OrderStage::Ordering), at)]);
        assert_eq!(planned.answer, BTreeMap::new());
    }

    #[test]
    fn a_failed_order_waits_longer_with_each_failure_in_a_row() {
        let none = Table::default();
        for (attempt, waits) in [(1, 15), (2, 30), (3, 60), (8, 24 * 60), (90, 24 * 60)] {
            let failed = OrderStage::Done(Err(OrderError("order invalid".to_owned())));
            let orders = table(&[(4, edge(&CLOUD), NOW, order(attempt, failed))]);
            let until = NOW + waits * MINUTE;
            let waiting = planned(&GUEST, &none, &orders, until - 1);
            assert_eq!((waiting.take, waiting.wake), (vec![], Some(until)));
            let taken = planned(&GUEST, &none, &orders, until);
            let next = order(attempt + 1, OrderStage::Ordering);
            assert_eq!(taken.take, [(next, When::At(Offset::from(4)))]);
        }
    }

    #[test]
    fn an_order_that_issued_frees_its_name_and_its_attempts_begin_again() {
        let issued = order(3, OrderStage::Done(Ok(())));
        let orders = table(&[(4, edge(&CLOUD), NOW, issued)]);
        let planned = planned(&GUEST, &Table::default(), &orders, NOW);
        let at = When::At(Offset::from(4));
        assert_eq!(planned.take, [(order(1, OrderStage::Ordering), at)]);
    }

    #[test]
    fn a_certificate_is_renewed_before_it_expires() {
        let held = certificate(&CLOUD, (2025, 11, 2), (2026, 1, 31));
        let certificates = table(&[(2, edge(&CLOUD), NOW, held)]);
        let none = Table::default();
        let lasting = planned(&CLOUD, &certificates, &none, NOW - 1);
        assert_eq!((lasting.take, lasting.wake), (vec![], Some(NOW)));
        let ending = planned(&CLOUD, &certificates, &none, NOW);
        assert_eq!(
            ending.take,
            [(order(1, OrderStage::Ordering), When::Absent)]
        );
    }

    /// Returns the retention period of `topic`, in milliseconds.
    fn kept(topic: &locket::schema::TopicName) -> u64 {
        let kept = (locket::schema::retention().into_iter())
            .find_map(|(kept, retention)| (kept == *topic).then_some(retention));
        let Some(Retention::Period(seconds)) = kept else {
            panic!("`{topic}` keeps a period: {kept:?}");
        };
        seconds * 1000
    }

    #[test]
    fn a_name_is_ordered_again_a_third_of_its_topics_periods_before_its_events_expire() {
        let issued = certificate(&CLOUD, (2026, 1, 1), (2026, 4, 1));
        let certificates = table(&[(2, edge(&CLOUD), NOW, issued)]);
        let orders = table(&[(3, edge(&CLOUD), NOW, order(1, OrderStage::Done(Ok(()))))]);
        let planned = planned(&CLOUD, &certificates, &orders, NOW);
        let renewal = planned.wake.expect("a renewal");
        for topic in [Certificate::TOPIC, Order::TOPIC] {
            let period = kept(&topic);
            assert!(
                renewal + period / 3 <= NOW + period,
                "`{topic}` renewed at {renewal}"
            );
        }
    }

    #[test]
    fn an_order_removed_from_its_topic_is_none_in_flight() {
        let challenged = order(2, OrderStage::Challenged { digest: DIGEST });
        let mut orders = table(&[(4, edge(&CLOUD), NOW, challenged)]);
        let removal = Record {
            topic: Order::TOPIC,
            offset: Offset::from(6),
            key: HOSTNAME.to_string(),
            value: None,
            author: edge(&CLOUD),
            time: NOW,
        };
        orders.apply(Item::Event(removal)).expect("a removal");
        let planned = planned(&GUEST, &Table::default(), &orders, NOW + MINUTE);
        assert_eq!(planned.answer, BTreeMap::new());
        let ordering = order(1, OrderStage::Ordering);
        assert_eq!(planned.take, [(ordering, When::Absent)]);
    }

    #[test]
    fn a_certificate_removed_from_its_topic_is_no_certificate_and_its_name_is_ordered_again() {
        let held = certificate(&CLOUD, (2025, 12, 1), (2026, 3, 1));
        let mut certificates = table(&[(2, edge(&CLOUD), NOW, held.clone())]);
        let removal = Record {
            topic: Certificate::TOPIC,
            offset: Offset::from(5),
            key: held.key().to_string(),
            value: None,
            author: edge(&CLOUD),
            time: NOW,
        };
        certificates.apply(Item::Event(removal)).expect("a removal");
        let planned = planned(&CLOUD, &certificates, &Table::default(), NOW);
        assert_eq!(planned.serve, BTreeMap::new());
        let ordering = order(1, OrderStage::Ordering);
        assert_eq!(planned.take, [(ordering, When::Absent)]);
    }

    #[test]
    fn a_chain_is_served_until_its_replacement_is_issued() {
        let held = certificate(&CLOUD, (2025, 10, 1), (2026, 1, 10));
        let certificates = table(&[(2, edge(&CLOUD), NOW, held.clone())]);
        let challenged = order(1, OrderStage::Challenged { digest: DIGEST });
        let orders = table(&[(4, edge(&CLOUD), NOW, challenged)]);
        let planned = planned(&CLOUD, &certificates, &orders, NOW + MINUTE);
        assert_eq!(planned.serve, BTreeMap::from([(HOSTNAME, held.chain)]));
        assert_eq!(planned.take, []);
    }

    #[test]
    fn an_edge_serves_its_own_certificates_and_removes_those_of_names_it_no_longer_serves() {
        let (from, to) = ((2025, 12, 1), (2026, 3, 1));
        let gone: Hostname = "gone.example.org".parse().expect("a hostname");
        let left = Certificate {
            name: gone.clone(),
            ..certificate(&CLOUD, from, to)
        };
        let certificates = table(&[
            (1, edge(&CLOUD), NOW, certificate(&CLOUD, from, to)),
            (2, edge(&GUEST), NOW, certificate(&GUEST, from, to)),
            (3, edge(&CLOUD), NOW, left),
        ]);
        let planned = planned(&CLOUD, &certificates, &Table::default(), NOW);
        assert_eq!(planned.serve.keys().collect::<Vec<_>>(), [&HOSTNAME]);
        let removed = Key {
            host: CLOUD,
            name: gone,
        };
        assert_eq!(planned.remove, [removed]);
        assert_eq!(planned.take, []);
    }
}
