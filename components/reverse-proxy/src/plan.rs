//! Which of this edge's names are due a certificate, and which of its certificates no name
//! needs: a pure function of the declaration's names, this edge's certificates on
//! `locket:certificate@1`, and the time.
//!
//! A name is due an order where this edge holds no certificate of it, or once its certificate
//! has a third of its validity left ([`renewal`]). An order this edge runs is never due, and one
//! that failed is due again after a wait that doubles with each failure, from [`BACKOFF`] to
//! [`LEASE`].

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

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
    BACKOFF.saturating_mul(1 << failures.saturating_sub(1).min(16)).min(LEASE)
}

/// Returns when the certificate `chain` begins with is renewed: when a third of its validity is
/// left, in seconds since the Unix epoch; `None` where `chain` is not PEM of an X.509
/// certificate valid after the Unix epoch.
pub(crate) fn renewal(chain: &str) -> Option<u64> {
    let first = CertificateDer::pem_slice_iter(chain.as_bytes()).next()?.ok()?;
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
    let names = declaration.components.values().flat_map(|component| &component.names);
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

/// What this edge knows of its names: those to hold a certificate for, its newest event of each
/// on the topic, and its own orders.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// The names to hold a certificate for; `None` until a declaration is read.
    declared: Option<BTreeSet<String>>,
    held: BTreeMap<String, Certificate>,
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
    /// Sets the names to hold a certificate for; `None` where no declaration is read.
    pub(crate) fn declare(&mut self, names: Option<BTreeSet<String>>) {
        self.declared = names;
    }

    /// Sets this edge's newest event of each name to `certificates`.
    pub(crate) fn hold(&mut self, certificates: Vec<Certificate>) {
        let held = certificates.into_iter().map(|held| (held.name.clone(), held));
        self.held = held.collect();
    }

    /// Records that this edge orders `name`.
    pub(crate) fn begin(&mut self, name: &str) {
        self.ordering.insert(name.to_owned());
    }

    /// Records that this edge's order of `name` ended at `now`, as `ok` says.
    pub(crate) fn end(&mut self, name: &str, ok: bool, now: u64) {
        self.ordering.remove(name);
        if ok {
            self.failed.remove(name);
            return;
        }
        let failures = self.failed.get(name).map_or(0, |failed| failed.failures) + 1;
        self.failed.insert(name.to_owned(), Failed { failures, until: now + backoff(failures) });
    }

    /// Returns when `name` is due an order, in seconds since the Unix epoch.
    fn due(&self, name: &str) -> u64 {
        let chain = self.held.get(name).and_then(|held| held.chain.as_deref());
        let renewal = chain.and_then(renewal).unwrap_or(0);
        let failed = self.failed.get(name).map_or(0, |failed| failed.until);
        renewal.max(failed)
    }

    /// Returns what is due at `now`, in seconds since the Unix epoch.
    pub(crate) fn plan(&self, now: u64) -> Plan {
        let Some(declared) = &self.declared else {
            return Plan::default();
        };
        let free = declared.iter().filter(|name| !self.ordering.contains(*name));
        let order = free.clone().filter(|name| self.due(name) <= now);
        let chain = |name: &String| self.held.get(name).and_then(|held| held.chain.clone());
        let remove = self.held.keys().filter(|name| !declared.contains(*name));
        Plan {
            order: order.map(|name| (name.clone(), chain(name))).collect(),
            remove: remove.cloned().collect(),
            wake: free.map(|name| self.due(name)).filter(|&due| due > now).min(),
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
        Certificate { host: "edge".into(), name: name.into(), chain, challenge }
    }

    fn state(declared: &[&str], certificates: Vec<Certificate>) -> State {
        let mut state = State::default();
        state.declare(Some(declared.iter().map(|&name| name.to_owned()).collect()));
        state.hold(certificates);
        state
    }

    #[test]
    fn a_certificate_is_renewed_with_a_third_of_its_validity_left() {
        assert_eq!(renewal(&chain()), Some(TO - 30 * DAY));
        assert_eq!(renewal(""), None);
    }

    #[test]
    fn nothing_is_ordered_before_a_declaration() {
        let mut state = State::default();
        state.hold(vec![certificate("example.org", None, None)]);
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
        let state = state(&["example.org"], vec![certificate("example.org", Some(chain.clone()), None)]);
        let renewal = TO - 30 * DAY;
        assert_eq!(state.plan(FROM + DAY), Plan { wake: Some(renewal), ..Plan::default() });
        assert_eq!(state.plan(renewal).order, [("example.org".to_owned(), Some(chain))]);
    }

    #[test]
    fn an_order_left_in_flight_by_a_restart_is_ordered_again_where_due() {
        let held = certificate("example.org", None, Some([1; 32]));
        assert_eq!(state(&["example.org"], vec![held]).plan(FROM).order.len(), 1);
        let held = certificate("example.org", Some(chain()), Some([1; 32]));
        assert!(state(&["example.org"], vec![held]).plan(FROM + DAY).order.is_empty());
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
        assert_eq!(state(&["example.org"], held).plan(FROM + DAY).remove, ["gone.example.org"]);
    }

    #[test]
    fn every_name_of_the_declaration_is_held_but_those_passed_through() {
        let component = |names: &[&str]| Component {
            source: Source::Blob(Object { hash: Hash([0; 32]), size: 0 }),
            world: World::default(),
            hosts: Vec::new(),
            names: names.iter().map(|&name| name.to_owned()).collect(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 0,
        };
        let declaration = Declaration {
            locket: "test".into(),
            serial: 1,
            hosts: BTreeMap::new(),
            stores: Vec::new(),
            components: BTreeMap::from([
                ("one".to_owned(), component(&["One.example.org"])),
                ("two".to_owned(), component(&["two.example.org", "git.example.org"])),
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
