//! Which names are due a certificate, and which certificates no name needs.
//!
//! The newest event of each name on [`Certificate`]'s topic is the name's state. A name is due an
//! order once its certificate has a third of its validity left, and its newest event is older
//! than [`LEASE`]: a younger one is an order in flight, or one that failed, which waits out the
//! lease before the name is ordered again.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::time::Duration;

use locket::Record;
use locket::certificate::Certificate;
use locket::declaration::Declaration;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use x509_parser::error::X509Error;

/// How long an order may take.
pub(crate) const LEASE: Duration = Duration::from_mins(15);

/// The newest event of a name, as the decision needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Held {
    /// The event's offset.
    pub(crate) offset: u64,
    /// When the log stored it, in seconds since the Unix epoch.
    pub(crate) time: u64,
    /// When its certificate is renewed, in seconds since the Unix epoch: 0 where it has none, or
    /// one that cannot be read.
    pub(crate) renewal: u64,
}

impl Held {
    /// Returns the state `record` gives its name, or `None` where it removes the name.
    pub(crate) fn of(record: &Record<Certificate>) -> Option<Held> {
        let certificate = record.value.as_ref()?;
        let renewal = certificate
            .chain
            .as_deref()
            .map_or(0, |chain| renewal(chain).unwrap_or(0));
        Some(Held {
            offset: record.offset,
            time: record.time / 1_000_000_000,
            renewal,
        })
    }

    /// Returns when the name is due an order, in seconds since the Unix epoch.
    pub(crate) fn due(&self) -> u64 {
        self.renewal.max(self.time + LEASE.as_secs())
    }
}

/// Why a certificate chain gives no renewal time.
#[derive(Debug, thiserror::Error)]
pub(crate) enum InvalidChain {
    /// The chain is not PEM.
    #[error("invalid PEM")]
    Pem(#[source] rustls::pki_types::pem::Error),
    /// The chain holds no certificate.
    #[error("empty certificate chain")]
    Empty,
    /// Its first certificate is not X.509.
    #[error("invalid certificate")]
    Certificate(#[source] x509_parser::nom::Err<X509Error>),
    /// Its validity is before the Unix epoch.
    #[error("certificate valid before the Unix epoch")]
    Epoch,
}

/// Returns when the certificate `chain` begins with is renewed: when a third of its validity is
/// left, in seconds since the Unix epoch.
///
/// # Errors
///
/// Returns [`InvalidChain`] where `chain` is not PEM of an X.509 certificate.
pub(crate) fn renewal(chain: &str) -> Result<u64, InvalidChain> {
    let first = CertificateDer::pem_slice_iter(chain.as_bytes())
        .next()
        .ok_or(InvalidChain::Empty)?
        .map_err(InvalidChain::Pem)?;
    let (_, certificate) =
        x509_parser::parse_x509_certificate(&first).map_err(InvalidChain::Certificate)?;
    let validity = certificate.validity();
    let seconds = |time: i64| u64::try_from(time).map_err(|_| InvalidChain::Epoch);
    let from = seconds(validity.not_before.timestamp())?;
    let to = seconds(validity.not_after.timestamp())?;
    Ok(to - to.saturating_sub(from) / 3)
}

/// Returns the DNS names `declaration` serves through `reverse-proxy`, in lowercase, but those
/// passed through.
pub(crate) fn names(
    declaration: &Declaration,
    passed: &BTreeMap<String, SocketAddr>,
) -> BTreeSet<String> {
    declaration
        .components
        .values()
        .flat_map(|component| &component.names)
        .map(|name| name.to_ascii_lowercase())
        .filter(|name| !passed.contains_key(name))
        .collect()
}

/// What `reverse-proxy` knows of the names: those to hold a certificate for, and the newest
/// event of each name on the topic.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// The names to hold a certificate for; `None` until a declaration is read.
    names: Option<BTreeSet<String>>,
    /// The newest event of each name the topic holds.
    held: BTreeMap<String, Held>,
}

/// What to do now, and when to look again.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The names due an order.
    pub(crate) order: Vec<String>,
    /// The names whose certificates no declared name needs.
    pub(crate) remove: Vec<String>,
    /// When the next name is due, in seconds since the Unix epoch; `None` where none will be.
    pub(crate) wake: Option<u64>,
}

impl State {
    /// Sets the names to hold a certificate for.
    pub(crate) fn declare(&mut self, names: BTreeSet<String>) {
        self.names = Some(names);
    }

    /// Sets the newest event of `name`: `None` where it removes the name.
    pub(crate) fn hold(&mut self, name: String, held: Option<Held>) {
        match held {
            Some(held) => self.held.insert(name, held),
            None => self.held.remove(&name),
        };
    }

    /// Returns what is due at `now`, in seconds since the Unix epoch.
    pub(crate) fn plan(&self, now: u64) -> Plan {
        let Some(names) = &self.names else {
            return Plan::default();
        };
        let due = |name: &String| self.held.get(name).map_or(0, Held::due);
        Plan {
            order: names
                .iter()
                .filter(|name| due(name) <= now)
                .cloned()
                .collect(),
            remove: self
                .held
                .keys()
                .filter(|name| !names.contains(*name))
                .cloned()
                .collect(),
            wake: names.iter().map(due).filter(|&due| due > now).min(),
        }
    }
}

#[cfg(test)]
mod tests {
    use locket::Principal;

    use super::*;

    const DAY: u64 = 24 * 60 * 60;

    /// Returns a self-signed certificate of `example.org` valid from 2026-01-01 to 2026-04-01.
    fn chain() -> String {
        let mut params = rcgen::CertificateParams::new(vec!["example.org".into()]).unwrap();
        params.not_before = rcgen::date_time_ymd(2026, 1, 1);
        params.not_after = rcgen::date_time_ymd(2026, 4, 1);
        let key = rcgen::KeyPair::generate().unwrap();
        params.self_signed(&key).unwrap().pem()
    }

    /// 2026-01-01 and 2026-04-01, in seconds since the Unix epoch.
    const FROM: u64 = 1_767_225_600;
    const TO: u64 = FROM + 90 * DAY;

    fn state(names: &[&str], held: &[(&str, Held)]) -> State {
        let mut state = State::default();
        state.declare(names.iter().map(|name| (*name).into()).collect());
        for (name, held) in held {
            state.hold((*name).into(), Some(*held));
        }
        state
    }

    #[test]
    fn renews_with_a_third_left() {
        assert_eq!(renewal(&chain()).unwrap(), TO - 30 * DAY);
        assert!(matches!(renewal(""), Err(InvalidChain::Empty)));
    }

    #[test]
    fn reads_a_record() {
        let record = |chain| Record {
            offset: 4,
            time: 5 * 1_000_000_000,
            author: Principal::Anonymous,
            key: "example.org".into(),
            value: Some(Certificate {
                name: "example.org".into(),
                chain,
                challenge: None,
            }),
        };
        let held = Held::of(&record(Some(chain()))).unwrap();
        assert_eq!(
            held,
            Held {
                offset: 4,
                time: 5,
                renewal: TO - 30 * DAY
            }
        );
        assert_eq!(Held::of(&record(None)).unwrap().renewal, 0);
        assert_eq!(
            Held::of(&Record {
                value: None,
                ..record(None)
            }),
            None
        );
    }

    #[test]
    fn orders_nothing_before_a_declaration() {
        let mut state = State::default();
        state.hold(
            "example.org".into(),
            Some(Held {
                offset: 1,
                time: 0,
                renewal: 0,
            }),
        );
        assert_eq!(state.plan(FROM), Plan::default());
    }

    #[test]
    fn orders_a_name_without_a_certificate() {
        let plan = state(&["example.org"], &[]).plan(FROM);
        assert_eq!(plan.order, ["example.org"]);
        assert_eq!(plan.wake, None);
    }

    #[test]
    fn waits_for_the_renewal() {
        let renewal = TO - 30 * DAY;
        let held = Held {
            offset: 1,
            time: FROM,
            renewal,
        };
        let state = state(&["example.org"], &[("example.org", held)]);
        assert_eq!(
            state.plan(FROM + DAY),
            Plan {
                wake: Some(renewal),
                ..Plan::default()
            }
        );
        assert_eq!(state.plan(renewal).order, ["example.org"]);
    }

    #[test]
    fn waits_out_an_order_in_flight() {
        let held = Held {
            offset: 1,
            time: FROM,
            renewal: 0,
        };
        let state = state(&["example.org"], &[("example.org", held)]);
        let leased = FROM + LEASE.as_secs();
        assert_eq!(
            state.plan(FROM + 1),
            Plan {
                wake: Some(leased),
                ..Plan::default()
            }
        );
        assert_eq!(state.plan(leased).order, ["example.org"]);
    }

    #[test]
    fn removes_what_no_name_needs() {
        let held = Held {
            offset: 1,
            time: FROM,
            renewal: TO,
        };
        let state = state(
            &["example.org"],
            &[("example.org", held), ("gone.org", held)],
        );
        assert_eq!(state.plan(FROM + DAY).remove, ["gone.org"]);
    }

    #[test]
    fn serves_every_name_but_those_passed_through() {
        use locket::declaration::{Component, Grants, Hosts, Source};

        let component = |names: &[&str]| Component {
            source: Source::Blob(locket::Blob {
                hash: locket::Hash([0; 32]),
                size: 0,
                media_type: "application/wasm".into(),
            }),
            world: Vec::new(),
            hosts: Hosts::Named(Vec::new()),
            names: names.iter().map(|name| (*name).into()).collect(),
            access: Vec::new(),
            settings: BTreeMap::new(),
            grants: Grants::default(),
            memory: 0,
        };
        let declaration = Declaration {
            locket: "test".into(),
            hosts: BTreeMap::new(),
            components: [
                ("one".into(), component(&["One.example.org"])),
                (
                    "two".into(),
                    component(&["two.example.org", "git.example.org"]),
                ),
            ]
            .into(),
            issuers: Vec::new(),
        };
        let passed = [("git.example.org".into(), "127.0.0.1:2222".parse().unwrap())].into();
        let names: Vec<_> = names(&declaration, &passed).into_iter().collect();
        assert_eq!(names, ["one.example.org", "two.example.org"]);
    }
}
