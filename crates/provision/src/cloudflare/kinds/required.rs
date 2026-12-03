//! The records the declaration requires of the zones: the `locket.dns` of the locket's own
//! modules, marked as the locket's; each host's `locket.dns` and an address record of each of its
//! `locket.names`, marked as the host's; and the records Resend requires of each domain a Resend
//! account lists. Each is in the declared zone that contains its name, the longest.
//!
//! A name's address record is the IP address of the external address of its cloud host, known
//! once Compute reserves it; a Resend domain's records are those Resend lists of it, known once
//! Resend holds the domain in its declared region. Until then each is [`Known::After`] the object
//! it is read from.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use declaration::ACCOUNTS;
use declaration::dns::{Content, Domain, Type};
use identity::Name;

use super::super::{COMMENT_LENGTH, Record, r2};
use super::Cloudflare;
use super::record::State;
use crate::engine::{Address, Context, Known, Observed};
use crate::google_cloud;
use crate::locket::Locket;
use crate::mark;
use crate::resend::{self, Resend};

/// What states a record: the locket's own modules, by the locket's name, a host, or a Resend
/// account, by its team.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Source<'a> {
    /// The modules `[locket] modules` lists.
    Locket(&'a str),
    /// A host of the locket.
    Host(&'a Name),
    /// A Resend account.
    Resend(&'a str),
}

impl fmt::Display for Source<'_> {
    /// Writes `locket <name>`, `host <name>` or `Resend account <team>`, the name quoted.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Locket(name) => write!(f, "locket `{name}`"),
            Source::Host(host) => write!(f, "host `{host}`"),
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

/// Why the declaration's records are refused.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(super) struct Conflict(String);

/// Returns the content of a DKIM key record of the Ed25519 public key `public` (RFC 8463).
pub(crate) fn dkim(public: &[u8; 32]) -> String {
    format!("v=DKIM1; k=ed25519; p={}", STANDARD.encode(public))
}

/// Returns every record the declaration of `cx` requires of the zones, the records of each
/// derived from what `cx` observes.
///
/// # Errors
///
/// [`Conflict`] when a record, a name or a Resend domain is in no declared zone, or a name is
/// not of a cloud host; a record is one Cloudflare refuses, or the locket's states a DKIM key; two
/// sources declare one record or one name's CNAME, two hosts one name, or a source one record
/// twice; a name holds an A, AAAA or CNAME record of another source; a host's mark is longer than
/// Cloudflare holds; or a Resend domain is no zone's apex.
pub(super) fn required<'a>(cx: &Context<'a, Cloudflare>) -> Result<Vec<Required<'a>>, Conflict> {
    let zones: Vec<&str> = cx
        .accounts
        .files::<Cloudflare>()
        .map(|(account, _)| account)
        .filter(|account| !r2::names(account))
        .collect();
    let zone = |name: &Domain| {
        zones
            .iter()
            .copied()
            .filter(|zone| name.within(zone))
            .max_by_key(|zone| zone.len())
    };
    let mut required: Vec<Required<'a>> = Vec::new();
    if let Some(locket) = cx.accounts.locket() {
        stated(locket, &zone, &mut required)?;
        named(locket, cx.observed, &zone, &mut required)?;
    }
    let mark = cx
        .accounts
        .locket()
        .map(|locket| mark::locket(&locket.owner.id));
    for (team, file) in cx.accounts.files::<Resend>() {
        for (domain, sending) in &file.domains {
            let source = Source::Resend(team);
            let zone = zone(domain).ok_or_else(|| outside(source, "domain", domain))?;
            // Resend's documentation leaves the names it lists for a subdomain's records
            // unstated, so only a zone's apex derives its records.
            if domain.as_str() != zone {
                return Err(Conflict(format!(
                    "unsupported domain `{domain}` of {source}: only a zone's apex, `{zone}`, \
                     derives the records Resend requires"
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
                        required.push(declared(zone, source, &record, mark.clone())?);
                    }
                }
                None => {
                    for (r#type, name) in resend::REQUIRED {
                        let name = domain.join(Some(&name.parse().expect("a label")));
                        required.push(Required {
                            zone,
                            source,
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

/// Adds each record the locket's modules and its hosts state to `required`.
fn stated<'a>(
    locket: &'a Locket,
    zone: &impl Fn(&Domain) -> Option<&'a str>,
    required: &mut Vec<Required<'a>>,
) -> Result<(), Conflict> {
    let sources = std::iter::once((Source::Locket(&locket.owner.name), &locket.records)).chain(
        (locket.hosts.iter()).map(|(name, host)| (Source::Host(name), &host.requirements.dns)),
    );
    for (source, records) in sources {
        for (base, records) in records {
            let zone = zone(base).ok_or_else(|| outside(source, "record", base))?;
            for record in records {
                let name = base.join(record.name.as_ref());
                let content = match (&record.content, source) {
                    (Content::Text(text), _) => text.clone(),
                    (Content::Dkim(key), Source::Host(host)) => {
                        let public = locket.hosts[host].dkim.get(key).ok_or_else(|| {
                            Conflict(format!("DKIM key `{key}` of host `{host}` not derived"))
                        })?;
                        dkim(public)
                    }
                    (Content::Dkim(key), _) => {
                        return Err(Conflict(format!(
                            "DKIM key `{key}` of {source}'s record `{name}`: a signing key is a \
                             host's, stated in a module the host lists"
                        )));
                    }
                };
                let stated = Record {
                    ttl: record.ttl,
                    proxied: record.proxied,
                    ..Record::derived(record.r#type, name, content, record.priority)
                };
                let claim = declared(zone, source, &stated, Some(marked(locket, source)?))?;
                if let Some(other) = required.iter().find(|other| same(other, &claim)) {
                    return Err(duplicate(other, &claim));
                }
                required.push(claim);
            }
        }
    }
    Ok(())
}

/// Adds an address record of each name the locket's hosts answer to, to `required`.
fn named<'a>(
    locket: &'a Locket,
    observed: &Observed,
    zone: &impl Fn(&Domain) -> Option<&'a str>,
    required: &mut Vec<Required<'a>>,
) -> Result<(), Conflict> {
    let mut named: BTreeMap<&Domain, &Name> = BTreeMap::new();
    for (host, stated) in &locket.hosts {
        let source = Source::Host(host);
        for name in &stated.requirements.names {
            let zone = zone(name).ok_or_else(|| outside(source, "name", name))?;
            let Some(cloud) = &stated.cloud else {
                return Err(Conflict(format!(
                    "name `{name}` of host `{host}`: only a cloud host has a public address its \
                     provider reports"
                )));
            };
            if let Some(other) = named.insert(name, host) {
                return Err(Conflict(format!(
                    "duplicate name `{name}`: hosts `{other}` and `{host}` name it"
                )));
            }
            let address = required.iter().find(|claim| {
                claim.zone == zone
                    && claim.name == name.as_str()
                    && ["A", "AAAA", "CNAME"].contains(&claim.r#type.as_str())
            });
            if let Some(claim) = address {
                return Err(Conflict(format!(
                    "name `{name}` of host `{host}`: {} declares `{} {}` at it",
                    claim.source, claim.r#type, claim.name
                )));
            }
            let key = google_cloud::address_key(cloud.zone.region(), &cloud.name);
            let ip = observed
                .get::<google_cloud::Address>(&cloud.project, &key)
                .and_then(|held| held.state.address.as_deref())
                .and_then(|address| address.parse::<IpAddr>().ok());
            let mark = marked(locket, source)?;
            match ip {
                Some(ip) => {
                    let r#type = if ip.is_ipv4() { Type::A } else { Type::Aaaa };
                    let record = Record::derived(r#type, name.clone(), ip.to_string(), None);
                    required.push(declared(zone, source, &record, Some(mark))?);
                }
                None => required.push(Required {
                    zone,
                    source,
                    r#type: Type::A.to_string(),
                    name: name.to_string(),
                    state: Known::After(Address::of::<google_cloud::Address>(&cloud.project, &key)),
                }),
            }
        }
    }
    Ok(())
}

/// Returns `record` of `source` in `zone`, marked `mark`.
///
/// # Errors
///
/// [`Conflict`] when Cloudflare refuses the record.
fn declared<'a>(
    zone: &'a str,
    source: Source<'a>,
    record: &Record,
    mark: Option<String>,
) -> Result<Required<'a>, Conflict> {
    record
        .validate()
        .map_err(|reason| Conflict(format!("record of {source}: {reason}")))?;
    let state = State::stated(record, mark);
    Ok(Required {
        zone,
        source,
        r#type: record.r#type.to_string(),
        name: record.name.to_string(),
        state: Known::Now(state),
    })
}

/// Returns the mark of what `source` states in `locket`.
///
/// # Errors
///
/// [`Conflict`] when the mark is longer than Cloudflare holds of a comment.
fn marked(locket: &Locket, source: Source<'_>) -> Result<String, Conflict> {
    let mark = match source {
        Source::Host(host) => mark::host(&locket.owner.id, host.as_str()),
        Source::Locket(_) | Source::Resend(_) => mark::locket(&locket.owner.id),
    };
    if mark.chars().count() > COMMENT_LENGTH {
        return Err(Conflict(format!(
            "mark `{mark}` of {source} is over Cloudflare's {COMMENT_LENGTH} characters"
        )));
    }
    Ok(mark)
}

/// Returns whether `a` and `b` are one record: of one zone, type and name, and one content or
/// both a CNAME, the one record of its name.
fn same(a: &Required<'_>, b: &Required<'_>) -> bool {
    let content = |required: &Required<'_>| match &required.state {
        Known::Now(state) => Some(state.content.clone()),
        Known::After(_) => None,
    };
    a.zone == b.zone
        && a.r#type == b.r#type
        && a.name == b.name
        && (a.r#type == "CNAME" || content(a) == content(b))
}

/// Returns the refusal of `claim`, which `other` already declares.
fn duplicate(other: &Required<'_>, claim: &Required<'_>) -> Conflict {
    let record = format!("{}/dns_record/{} {}", claim.zone, claim.r#type, claim.name);
    Conflict(if other.source == claim.source {
        format!(
            "duplicate record `{record}`: {} declares it twice",
            claim.source
        )
    } else {
        format!(
            "duplicate record `{record}`: {} and {} declare it",
            other.source, claim.source
        )
    })
}

/// Returns the refusal of `name`, a `what` of `source` in no declared zone.
fn outside(source: Source<'_>, what: &str, name: &Domain) -> Conflict {
    Conflict(format!(
        "{what} `{name}` of {source} is in no zone: declare the zone that holds it as \
         `{ACCOUNTS}/cloudflare/<zone>.toml`"
    ))
}

/// Returns the record Resend lists as `listed` for `domain`, its name relative to the domain.
///
/// # Errors
///
/// [`Conflict`] when its type or name is one a Cloudflare record cannot hold.
fn from_resend(domain: &Domain, listed: &resend::Record) -> Result<Record, Conflict> {
    let refused = || {
        Conflict(format!(
            "unsupported record `{} {}` Resend requires of `{domain}`",
            listed.r#type, listed.name
        ))
    };
    let r#type: Type = serde_json::from_value(serde_json::Value::from(listed.r#type.clone()))
        .map_err(|_| refused())?;
    let name = match listed.name.as_str() {
        "" | "@" => domain.clone(),
        name => match name.parse::<Domain>() {
            Ok(name) if name.within(domain.as_str()) => name,
            Ok(name) => domain.join(Some(&name)),
            Err(_) => return Err(refused()),
        },
    };
    Ok(Record::derived(
        r#type,
        name,
        listed.value.clone(),
        listed.priority,
    ))
}

/// Returns a note of each domain the locket declares an SPF record of that permits a sender, and
/// no Resend account lists, in the zone `zone` of `required`.
pub(super) fn unsent(cx: &Context<'_, Cloudflare>, required: &[Required<'_>]) -> Vec<String> {
    let listed: Vec<&Domain> = cx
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
