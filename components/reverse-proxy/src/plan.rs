//! Which of this edge's hostnames are due a certificate, which of its certificates no hostname
//! needs, and which challenge it answers for each hostname: a pure function of the declaration's
//! hostnames, the events of `locket:certificate@1` as this edge has read them, and the time.
//!
//! A name is due an order where this edge holds no certificate of it, or once its certificate
//! has a third of its validity left ([`renewal`]). An order this edge runs is never due, and one
//! that failed is due again after the next of [`WAITS`].
//!
//! A handshake presents one challenge for a name, so one order of a name is in flight at a time
//! across the edges. Another host's event of a name that holds a challenge, first read less than
//! [`LEASE`] ago, is an order in flight: this edge begins none of the name until it ends. Where
//! two edges have both published a challenge, the host whose name sorts first proceeds, and the
//! other withdraws its challenge and waits ([`State::proceeds`]); every edge answers the challenge
//! of the host that sorts first ([`State::answering`]), and an order that fails while another
//! host's is in flight waits for it, with no backoff.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};
use locket::schema::Name;
use locket::schema::certificate::Certificate;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;

/// How long an order may take, and the longest wait between two reads of the topics, in seconds.
pub(crate) const LEASE: u64 = 15 * 60;

/// The waits after each failure in a row: from a minute, doubled, up to [`LEASE`], without end.
pub(crate) const WAITS: ExponentialBuilder = ExponentialBuilder::new()
    .with_min_delay(Duration::from_secs(60))
    .with_max_delay(Duration::from_secs(LEASE))
    .without_max_times();

/// Returns the wait after the `failures`th failure in a row, in seconds: the `failures`th of
/// [`WAITS`], the first where `failures` is 0.
pub(crate) fn backoff(failures: u32) -> u64 {
    WAITS
        .build()
        .nth(usize::try_from(failures.saturating_sub(1)).unwrap_or(usize::MAX))
        .expect("the waits are without end")
        .as_secs()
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

/// What this edge knows of its hostnames: those to hold a certificate for, its newest event of each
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
