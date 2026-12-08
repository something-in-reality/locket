//! Which of this edge's names are due a certificate, which of its certificates no name needs,
//! and which challenge it answers for each name: a pure function of the declaration's names, the
//! events of `locket:certificate@1` as this edge has read them, and the time.
//!
//! A name is due an order where this edge holds no certificate of it, or once its certificate
//! has a third of its validity left ([`renewal`]). An order this edge runs is never due, and one
//! that failed is due again after a wait that doubles with each failure, from [`BACKOFF`] to
//! [`LEASE`].
//!
//! A handshake presents one challenge for a name, so one order of a name is in flight at a time
//! across the edges. Another host's event of a name that holds a challenge, first read less than
//! [`LEASE`] ago, is an order in flight: this edge begins none of the name until it ends. Where
//! two edges have both published a challenge, the host whose name sorts first proceeds, and the
//! other withdraws its challenge and waits ([`State::proceeds`]); every edge answers the challenge
//! of the host that sorts first ([`State::answering`]), and an order that fails while another
//! host's is in flight waits for it, with no backoff.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::time::Duration;

use locket::Name;
use locket::certificate::Certificate;
use locket::declaration::Declaration;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;

/// How long an order may take, and the longest wait between two reads of the topics, in seconds.
pub(crate) const LEASE: u64 = 15 * 60;

/// How long the first wait after a failed order is, in seconds.
pub(crate) const BACKOFF: u64 = 60;

/// Returns the wait after the `failures`th failure in a row, in seconds: [`BACKOFF`], doubled
/// after each, up to [`LEASE`].
pub(crate) fn backoff(failures: u32) -> u64 {
    let (first, longest) = (Duration::from_secs(BACKOFF), Duration::from_secs(LEASE));
    locket::backoff(first, longest, failures).as_secs()
}

/// Returns when the certificate `chain` begins with is renewed: when a third of its validity is
/// left, in seconds since the Unix epoch; `None` where `chain` is not PEM of an X.509
/// certificate valid after the Unix epoch.
pub(crate) fn renewal(chain: &str) -> Option<u64> {
    let first = CertificateDer::pem_slice_iter(chain.as_bytes())
        .next()?
        .ok()?;
    let (_, certificate) = x509_parser::parse_x509_certificate(&first).ok()?;
    let validity = certificate.validity();
    let from = u64::try_from(validity.not_before.timestamp()).ok()?;
    let to = u64::try_from(validity.not_after.timestamp()).ok()?;
    Some(to - to.saturating_sub(from) / 3)
}

/// Returns the DNS names `declaration`'s components serve, in lowercase, but those `passed`
/// passes through.
pub(crate) fn names(
    declaration: &Declaration,
    passed: &BTreeMap<String, SocketAddr>,
) -> BTreeSet<String> {
    let names = declaration
        .components
        .values()
        .flat_map(|component| &component.names);
    names
        .map(|name| name.to_ascii_lowercase())
        .filter(|name| !passed.contains_key(name))
        .collect()
}

/// The failed orders of a name, and when it is due again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Failed {
    failures: u32,
    until: u64,
}

/// Another host's event, and when this edge first read it, in seconds since the Unix epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Read {
    certificate: Certificate,
    first: u64,
}

/// What this edge knows of its names: those to hold a certificate for, its newest event of each
/// on the topic, the other hosts' events of them, and its own orders.
#[derive(Debug)]
pub(crate) struct State {
    /// The host the edge runs on.
    host: Name,
    /// The names to hold a certificate for; `None` until a declaration is read.
    declared: Option<BTreeSet<String>>,
    held: BTreeMap<String, Certificate>,
    /// The other hosts' events, by name and host.
    others: BTreeMap<(String, Name), Read>,
    failed: BTreeMap<String, Failed>,
    ordering: BTreeSet<String>,
}

/// What to do now, and when to look again.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The names due an order, each with the chain it replaces, which is served until the next
    /// is issued.
    pub(crate) order: Vec<(String, Option<String>)>,
    /// The names whose certificates no declared name needs.
    pub(crate) remove: Vec<String>,
    /// When the next name is due, in seconds since the Unix epoch; `None` where none will be.
    pub(crate) wake: Option<u64>,
}

impl State {
    /// Returns what the edge on `host` knows before it reads anything.
    pub(crate) fn new(host: &Name) -> State {
        State {
            host: host.clone(),
            declared: None,
            held: BTreeMap::new(),
            others: BTreeMap::new(),
            failed: BTreeMap::new(),
            ordering: BTreeSet::new(),
        }
    }

    /// Sets the names to hold a certificate for; `None` where no declaration is read.
    pub(crate) fn declare(&mut self, names: Option<BTreeSet<String>>) {
        self.declared = names;
    }

    /// Sets this edge's newest event of each name to `own`, and the other hosts' to `others`,
    /// read at `now`: an event read before keeps the time it was first read.
    pub(crate) fn hold(&mut self, own: Vec<Certificate>, others: Vec<Certificate>, now: u64) {
        self.held = own
            .into_iter()
            .map(|held| (held.name.clone(), held))
            .collect();
        let others = others.into_iter().map(|certificate| {
            let key = (certificate.name.clone(), certificate.host.clone());
            let first = match self.others.get(&key) {
                Some(read) if read.certificate == certificate => read.first,
                _ => now,
            };
            (key, Read { certificate, first })
        });
        self.others = others.collect();
    }

    /// Records that this edge orders `name`.
    pub(crate) fn begin(&mut self, name: &str) {
        self.ordering.insert(name.to_owned());
    }

    /// Records that this edge's order of `name` ended at `now`, as `ok` says. A failure while
    /// another host's order of the name is in flight waits for that order, and adds no backoff.
    pub(crate) fn end(&mut self, name: &str, ok: bool, now: u64) {
        self.ordering.remove(name);
        if ok {
            self.failed.remove(name);
            return;
        }
        if self.in_flight(name, now).next().is_some() {
            return;
        }
        let failures = self.failed.get(name).map_or(0, |failed| failed.failures) + 1;
        let until = now + backoff(failures);
        self.failed
            .insert(name.to_owned(), Failed { failures, until });
    }

    /// Returns whether this edge's order of `name`, its challenge published, proceeds at `now`:
    /// where no host whose name sorts before this edge's has an order of it in flight.
    pub(crate) fn proceeds(&self, name: &str, now: u64) -> bool {
        !self
            .in_flight(name, now)
            .any(|read| read.certificate.host < self.host)
    }

    /// Returns the digest of the challenge this edge answers for each name at `now`: of the
    /// orders in flight, its own and the other hosts', that of the host whose name sorts first.
    pub(crate) fn answering(&self, now: u64) -> BTreeMap<String, [u8; 32]> {
        let own = self
            .held
            .values()
            .filter(|held| self.ordering.contains(&held.name));
        let others = self
            .others
            .values()
            .filter(|read| read.first + LEASE > now)
            .map(|read| &read.certificate);
        let mut answering: BTreeMap<String, (&str, [u8; 32])> = BTreeMap::new();
        for certificate in own.chain(others) {
            let Some(digest) = certificate.challenge else {
                continue;
            };
            let first = answering
                .get(&certificate.name)
                .is_none_or(|(host, _)| certificate.host.as_str() < *host);
            if first {
                let answered = (certificate.host.as_str(), digest);
                answering.insert(certificate.name.clone(), answered);
            }
        }
        answering
            .into_iter()
            .map(|(name, (_, digest))| (name, digest))
            .collect()
    }

    /// Returns the other hosts' orders of `name` in flight at `now`: their events of it that hold
    /// a challenge and were first read less than [`LEASE`] ago.
    fn in_flight(&self, name: &str, now: u64) -> impl Iterator<Item = &Read> {
        let of = self
            .others
            .iter()
            .filter(move |((named, _), _)| named == name);
        of.map(|(_, read)| read)
            .filter(move |read| read.certificate.challenge.is_some() && read.first + LEASE > now)
    }

    /// Returns when `name` is due an order at `now`, in seconds since the Unix epoch.
    fn due(&self, name: &str, now: u64) -> u64 {
        let chain = self.held.get(name).and_then(|held| held.chain.as_deref());
        let renewal = chain.and_then(renewal).unwrap_or(0);
        let failed = self.failed.get(name).map_or(0, |failed| failed.until);
        let in_flight = self.in_flight(name, now).map(|read| read.first + LEASE);
        renewal.max(failed).max(in_flight.max().unwrap_or(0))
    }

    /// Returns what is due at `now`, in seconds since the Unix epoch.
    pub(crate) fn plan(&self, now: u64) -> Plan {
        let Some(declared) = &self.declared else {
            return Plan::default();
        };
        let free = declared
            .iter()
            .filter(|name| !self.ordering.contains(*name));
        let order = free.clone().filter(|name| self.due(name, now) <= now);
        let chain = |name: &String| self.held.get(name).and_then(|held| held.chain.clone());
        let remove = self.held.keys().filter(|name| !declared.contains(*name));
        Plan {
            order: order.map(|name| (name.clone(), chain(name))).collect(),
            remove: remove.cloned().collect(),
            wake: free
                .map(|name| self.due(name, now))
                .filter(|&due| due > now)
                .min(),
        }
    }
}

#[cfg(test)]
mod tests {
    use locket::Hash;
    use locket::blob::Object;
    use locket::declaration::{Component, Grants, Source, World};

    use super::*;

    const DAY: u64 = 24 * 60 * 60;

    /// 2026-01-01, in seconds since the Unix epoch.
    const FROM: u64 = 1_767_225_600;

    /// 2026-04-01.
    const TO: u64 = FROM + 90 * DAY;

    /// Returns a self-signed certificate of `example.org` valid from 2026-01-01 to 2026-04-01.
    fn chain() -> String {
        let mut params = rcgen::CertificateParams::new(vec!["example.org".into()]).expect("a name");
        params.not_before = rcgen::date_time_ymd(2026, 1, 1);
        params.not_after = rcgen::date_time_ymd(2026, 4, 1);
        let key = rcgen::KeyPair::generate().expect("a key");
        params.self_signed(&key).expect("a certificate").pem()
    }

    fn certificate(name: &str, chain: Option<String>, challenge: Option<[u8; 32]>) -> Certificate {
        Certificate {
            host: Name::from_static("edge"),
            name: name.into(),
            chain,
            challenge,
        }
    }

    /// Returns the event of `host` of `example.org`, with `challenge` and no chain.
    fn of(host: &str, challenge: Option<[u8; 32]>) -> Certificate {
        Certificate {
            host: host.parse().expect("a name"),
            ..certificate("example.org", None, challenge)
        }
    }

    fn state(declared: &[&str], certificates: Vec<Certificate>) -> State {
        let mut state = State::new(&Name::from_static("edge"));
        state.declare(Some(declared.iter().map(|&name| name.to_owned()).collect()));
        state.hold(certificates, Vec::new(), FROM);
        state
    }

    /// Returns the state of the edge on `host`, `example.org` declared, having read `others` at
    /// `read`.
    fn reading(host: &str, others: Vec<Certificate>, read: u64) -> State {
        let mut state = State::new(&host.parse().expect("a name"));
        state.declare(Some(BTreeSet::from(["example.org".to_owned()])));
        state.hold(Vec::new(), others, read);
        state
    }

    #[test]
    fn an_order_is_not_begun_while_another_host_s_challenge_first_read_is_younger_than_the_lease() {
        let mut state = reading("west", vec![of("edge", Some([1; 32]))], FROM);
        state.hold(Vec::new(), vec![of("edge", Some([1; 32]))], FROM + 60);
        let leased = FROM + LEASE;
        let waiting = Plan {
            wake: Some(leased),
            ..Plan::default()
        };
        assert_eq!(state.plan(FROM + 60), waiting);
        assert_eq!(state.plan(leased).order.len(), 1);
    }

    #[test]
    fn another_host_s_event_with_no_challenge_holds_no_order() {
        let other = Certificate {
            chain: Some(chain()),
            ..of("edge", None)
        };
        assert_eq!(reading("west", vec![other], FROM).plan(FROM).order.len(), 1);
    }

    #[test]
    fn an_order_is_begun_once_another_host_s_order_ends() {
        let mut state = reading("west", vec![of("edge", Some([1; 32]))], FROM);
        assert!(state.plan(FROM + 1).order.is_empty());
        state.hold(Vec::new(), vec![of("edge", None)], FROM + 2);
        assert_eq!(state.plan(FROM + 2).order.len(), 1);
    }

    #[test]
    fn of_two_hosts_that_published_a_challenge_the_one_whose_name_sorts_first_proceeds() {
        let edge = reading("edge", vec![of("west", Some([2; 32]))], FROM);
        assert!(edge.proceeds("example.org", FROM + 1));
        let west = reading("west", vec![of("edge", Some([1; 32]))], FROM);
        assert!(!west.proceeds("example.org", FROM + 1));
        assert!(
            west.proceeds("example.org", FROM + LEASE),
            "a lapsed challenge is no order"
        );
    }

    #[test]
    fn every_edge_answers_the_challenge_of_the_host_whose_name_sorts_first() {
        let mut west = reading("west", Vec::new(), FROM);
        west.begin("example.org");
        let own = of("west", Some([2; 32]));
        west.hold(vec![own.clone()], vec![of("edge", Some([1; 32]))], FROM);
        let edge_first = BTreeMap::from([("example.org".to_owned(), [1; 32])]);
        assert_eq!(west.answering(FROM + 1), edge_first);
        let mut edge = reading("edge", Vec::new(), FROM);
        edge.begin("example.org");
        edge.hold(vec![of("edge", Some([1; 32]))], vec![own], FROM);
        assert_eq!(edge.answering(FROM + 1), edge_first);
    }

    #[test]
    fn a_lapsed_challenge_or_this_edge_s_own_with_no_order_in_flight_is_not_answered() {
        let mut state = reading("west", vec![of("edge", Some([1; 32]))], FROM);
        assert!(state.answering(FROM + LEASE).is_empty());
        state.hold(vec![of("west", Some([2; 32]))], Vec::new(), FROM);
        assert!(
            state.answering(FROM).is_empty(),
            "a challenge left by a restart"
        );
    }

    #[test]
    fn an_order_that_fails_while_another_host_s_is_in_flight_waits_for_it_with_no_backoff() {
        let mut state = reading("west", vec![of("edge", Some([1; 32]))], FROM);
        state.begin("example.org");
        state.end("example.org", false, FROM + 1);
        state.hold(Vec::new(), vec![of("edge", None)], FROM + 2);
        assert_eq!(state.plan(FROM + 2).order.len(), 1);
    }

    #[test]
    fn a_certificate_is_renewed_with_a_third_of_its_validity_left() {
        assert_eq!(renewal(&chain()), Some(TO - 30 * DAY));
        assert_eq!(renewal(""), None);
    }

    #[test]
    fn nothing_is_ordered_before_a_declaration() {
        let mut state = State::new(&Name::from_static("edge"));
        state.hold(
            vec![certificate("example.org", None, None)],
            Vec::new(),
            FROM,
        );
        assert_eq!(state.plan(FROM), Plan::default());
    }

    #[test]
    fn a_name_without_a_certificate_is_ordered_now() {
        let plan = state(&["example.org"], Vec::new()).plan(FROM);
        assert_eq!(plan.order, [("example.org".to_owned(), None)]);
        assert_eq!(plan.wake, None);
    }

    #[test]
    fn a_certificate_is_ordered_again_at_its_renewal_keeping_its_chain_until_the_next() {
        let chain = chain();
        let state = state(
            &["example.org"],
            vec![certificate("example.org", Some(chain.clone()), None)],
        );
        let renewal = TO - 30 * DAY;
        assert_eq!(
            state.plan(FROM + DAY),
            Plan {
                wake: Some(renewal),
                ..Plan::default()
            }
        );
        assert_eq!(
            state.plan(renewal).order,
            [("example.org".to_owned(), Some(chain))]
        );
    }

    #[test]
    fn an_order_left_in_flight_by_a_restart_is_ordered_again_where_due() {
        let held = certificate("example.org", None, Some([1; 32]));
        assert_eq!(
            state(&["example.org"], vec![held]).plan(FROM).order.len(),
            1
        );
        let held = certificate("example.org", Some(chain()), Some([1; 32]));
        assert!(
            state(&["example.org"], vec![held])
                .plan(FROM + DAY)
                .order
                .is_empty()
        );
    }

    #[test]
    fn a_name_this_edge_orders_is_not_due() {
        let mut state = state(&["example.org"], Vec::new());
        state.begin("example.org");
        assert_eq!(state.plan(FROM), Plan::default());
        state.end("example.org", true, FROM);
        assert_eq!(state.plan(FROM).order.len(), 1);
    }

    #[test]
    fn a_failed_order_is_due_again_after_a_wait_that_doubles_up_to_the_lease() {
        let mut state = state(&["example.org"], Vec::new());
        let mut waits = Vec::new();
        for _ in 0..6 {
            state.begin("example.org");
            state.end("example.org", false, FROM);
            waits.push(state.plan(FROM).wake.map(|wake| wake - FROM));
        }
        assert_eq!(waits, [60, 120, 240, 480, 900, 900].map(Some));
        state.end("example.org", true, FROM);
        assert_eq!(state.plan(FROM).order.len(), 1);
    }

    #[test]
    fn a_certificate_no_declared_name_needs_is_removed() {
        let held = vec![
            certificate("example.org", Some(chain()), None),
            certificate("gone.example.org", Some(chain()), None),
        ];
        assert_eq!(
            state(&["example.org"], held).plan(FROM + DAY).remove,
            ["gone.example.org"]
        );
    }

    #[test]
    fn every_name_of_the_declaration_is_held_but_those_passed_through() {
        let component = |names: &[&str]| Component {
            source: Source::Blob(Object {
                hash: Hash([0; 32]),
                size: 0,
            }),
            world: World::default(),
            hosts: Vec::new(),
            names: names.iter().map(|&name| name.to_owned()).collect(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 0,
        };
        let declaration = Declaration {
            locket: Name::from_static("test"),
            serial: 1,
            hosts: BTreeMap::new(),
            stores: Vec::new(),
            components: BTreeMap::from([
                (Name::from_static("one"), component(&["One.example.org"])),
                (
                    Name::from_static("two"),
                    component(&["two.example.org", "git.example.org"]),
                ),
            ]),
            topics: BTreeMap::new(),
            issuer: None,
        };
        let passed = BTreeMap::from([(
            "git.example.org".to_owned(),
            "127.0.0.1:2222".parse().expect("an address"),
        )]);
        let names: Vec<String> = names(&declaration, &passed).into_iter().collect();
        assert_eq!(names, ["one.example.org", "two.example.org"]);
    }
}
