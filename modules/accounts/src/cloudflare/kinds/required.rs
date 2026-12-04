//! The records the locket requires of the zones: each record the mapping places in a zone
//! ([`crate::locket`]), marked as its source's; an address record of each name a host requires;
//! and the records Resend requires of each domain a Resend account lists.
//!
//! A name's address record is the IP address of the external address of its cloud host, known
//! once Compute reserves it; a Resend domain's records are those Resend lists of it, known once
//! Resend holds the domain in its declared region. Until then each is [`Known::After`] the object
//! it is read from.

use std::fmt;
use std::net::IpAddr;

use provider::{DomainName, RecordType};

use super::super::Record;
use super::Cloudflare;
use super::record::State;
use crate::engine::{Address, Context, Known};
use crate::google_cloud;
use crate::resend::{self, Resend};

/// What requires a record: the locket or one of its hosts, or a Resend account, by its team.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Source<'a> {
    /// The locket or one of its hosts.
    Locket(crate::locket::Source),
    /// A Resend account.
    Resend(&'a str),
}

impl fmt::Display for Source<'_> {
    /// Writes `the locket`, `host <name>` or `Resend account <team>`, the name quoted.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Locket(source) => source.fmt(f),
            Source::Resend(team) => write!(f, "Resend account `{team}`"),
        }
    }
}

/// A record a source requires of a zone.
#[derive(Debug, Clone)]
pub(super) struct Required<'a> {
    /// The zone.
    pub(super) zone: &'a str,
    /// What states it.
    pub(super) source: Source<'a>,
    /// Its type, as `A`.
    pub(super) r#type: String,
    /// Its name, in full, as records are compared.
    pub(super) name: String,
    /// Its fields, or the object they are read from while that is not held.
    pub(super) state: Known<State>,
}

/// Why the records Resend requires are refused.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(super) struct Conflict(String);

/// Returns every record the locket and the Resend accounts of `cx` require of the zones, the
/// records of each derived from what `cx` observes.
///
/// # Errors
///
/// [`Conflict`] when a Resend domain is in no declared zone or is no zone's apex, or Resend
/// lists a record a Cloudflare record cannot hold.
pub(super) fn required<'a>(cx: &Context<'a, Cloudflare>) -> Result<Vec<Required<'a>>, Conflict> {
    let locket = cx.locket();
    let mut required: Vec<Required<'a>> = Vec::new();
    for stated in &locket.records {
        let mark = stated.source.mark(&locket.owner);
        let source = Source::Locket(stated.source.clone());
        required.push(declared(&stated.zone, source, &stated.record, Some(mark)));
    }
    for named in &locket.names {
        let host = crate::locket::Source::Host(named.host.clone());
        let mark = host.mark(&locket.owner);
        let source = Source::Locket(host);
        let key = google_cloud::address_key(&named.region, named.host.as_str());
        let ip = (cx.observed)
            .get::<google_cloud::Address>(&named.project, &key)
            .and_then(|held| held.state.address.as_deref())
            .and_then(|address| address.parse::<IpAddr>().ok());
        required.push(match ip {
            Some(ip) => {
                let r#type = if ip.is_ipv4() {
                    RecordType::A
                } else {
                    RecordType::Aaaa
                };
                let record = Record {
                    r#type,
                    name: named.name.clone(),
                    content: ip.to_string(),
                    priority: None,
                };
                declared(&named.zone, source, &record, Some(mark))
            }
            None => Required {
                zone: &named.zone,
                source,
                r#type: RecordType::A.to_string(),
                name: named.name.to_string(),
                state: Known::After(Address::of::<google_cloud::Address>(&named.project, &key)),
            },
        });
    }
    let zones: Vec<&str> = (locket.records.iter().map(|stated| stated.zone.as_str()))
        .chain(
            cx.accounts
                .files::<Cloudflare>()
                .map(|(account, _)| account),
        )
        .collect();
    let mark = crate::mark::locket(&locket.owner.id);
    for (team, file) in cx.accounts.files::<Resend>() {
        for (domain, sending) in &file.domains {
            let source = || Source::Resend(team);
            let zone = crate::dns::zone(zones.iter().copied(), domain).ok_or_else(|| {
                Conflict(format!(
                    "domain `{domain}` of {} is in no zone: declare the zone that holds \
                     it as `accounts/cloudflare/<zone>.toml`",
                    source()
                ))
            })?;
            // Resend's documentation leaves the names it lists for a subdomain's records
            // unstated, so only a zone's apex derives its records.
            if domain.as_str() != zone {
                return Err(Conflict(format!(
                    "unsupported domain `{domain}` of {}: only a zone's apex, `{zone}`, \
                     derives the records Resend requires",
                    source()
                )));
            }
            let at = Address::of::<resend::Domain>(team, domain);
            let held = cx
                .observed
                .get::<resend::Domain>(team, domain)
                .map(|held| &held.state)
                .filter(|held| {
                    held.region == sending.region.to_string() && !held.records.is_empty()
                });
            match held {
                Some(held) => {
                    for listed in &held.records {
                        let record = from_resend(domain, listed)?;
                        required.push(declared(zone, source(), &record, Some(mark.clone())));
                    }
                }
                None => {
                    for (r#type, name) in resend::REQUIRED {
                        let name = crate::dns::join(domain, Some(name))
                            .map_err(|error| Conflict(error.to_string()))?;
                        required.push(Required {
                            zone,
                            source: source(),
                            r#type: r#type.to_string(),
                            name: name.to_string(),
                            state: Known::After(at.clone()),
                        });
                    }
                }
            }
        }
    }
    Ok(required)
}

/// Returns `record` of `source` in `zone`, marked `mark`.
fn declared<'a>(
    zone: &'a str,
    source: Source<'a>,
    record: &Record,
    mark: Option<String>,
) -> Required<'a> {
    Required {
        zone,
        source,
        r#type: record.r#type.to_string(),
        name: record.name.to_string(),
        state: Known::Now(State::stated(record, mark)),
    }
}

/// Returns the record Resend lists as `listed` for `domain`, its name relative to the domain.
///
/// # Errors
///
/// [`Conflict`] when its type or name is one a Cloudflare record cannot hold.
fn from_resend(domain: &DomainName, listed: &resend::Record) -> Result<Record, Conflict> {
    let refused = || {
        Conflict(format!(
            "unsupported record `{} {}` Resend requires of `{domain}`",
            listed.r#type, listed.name
        ))
    };
    let r#type: RecordType = listed.r#type.parse().map_err(|_| refused())?;
    let name = match listed.name.as_str() {
        "" | "@" => domain.clone(),
        name => match name.parse::<DomainName>() {
            Ok(name) if name.is_within(domain) => name,
            Ok(_) => crate::dns::join(domain, Some(name)).map_err(|_| refused())?,
            Err(_) => return Err(refused()),
        },
    };
    Ok(Record {
        r#type,
        name,
        content: listed.value.clone(),
        priority: listed.priority,
    })
}

/// Returns a note of each domain the locket requires an SPF record of that permits a sender, and
/// no Resend account lists, in the zone `zone` of `required`.
pub(super) fn unsent(cx: &Context<'_, Cloudflare>, required: &[Required<'_>]) -> Vec<String> {
    let listed: Vec<&DomainName> = cx
        .accounts
        .files::<Resend>()
        .flat_map(|(_, file)| file.domains.keys())
        .collect();
    let mut notes: Vec<String> = required
        .iter()
        .filter(|claim| claim.zone == cx.account && claim.r#type == "TXT")
        .filter(|claim| !matches!(claim.source, Source::Resend(_)))
        .filter(|claim| match &claim.state {
            Known::Now(state) => sends(&state.content),
            Known::After(_) => false,
        })
        .filter(|claim| !listed.iter().any(|domain| domain.as_str() == claim.name))
        .map(|claim| format!("`{}` sends mail and no Resend account lists it", claim.name))
        .collect();
    notes.dedup();
    notes
}

/// Returns whether `text`, a TXT record's text, is an SPF record that permits a sender: any
/// other than `v=spf1 -all` (RFC 7208).
fn sends(text: &str) -> bool {
    let mut terms = text.split_whitespace();
    terms.next() == Some("v=spf1") && terms.ne(["-all"])
}
