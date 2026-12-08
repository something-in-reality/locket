//! The DNS records of the account's zones: a record's canonical form, how Cloudflare holds and
//! writes it, the zone it is in, and the plan.
//!
//! A record is compared in its canonical form: its name and any host name in its data in
//! Punycode, lower case, without a trailing dot; an address in its standard notation; a TXT
//! record as its text, whatever its quoting; CAA data with its value quoted; TLSA data in lower
//! case hexadecimal.

use std::borrow::Cow;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use locket::dns::{Kind, Record};
use locket::provider::Change;
use provider::Failure;

use crate::wire::{Data, DnsRecord, WriteRecord, Zone};

/// A record's data, by its type.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    /// The host name of a CNAME or NS record.
    Host(String),
    Txt(String),
    Mx { preference: u16, exchange: String },
    Srv { priority: u16, weight: u16, port: u16, target: String },
    Caa { flags: u8, tag: String, value: String },
    Tlsa { usage: u8, selector: u8, matching_type: u8, certificate: String },
}

impl fmt::Display for Value {
    /// Writes the data in its type's presentation format.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::A(address) => write!(f, "{address}"),
            Value::Aaaa(address) => write!(f, "{address}"),
            Value::Host(host) | Value::Txt(host) => f.write_str(host),
            Value::Mx { preference, exchange } => write!(f, "{preference} {exchange}"),
            Value::Srv { priority, weight, port, target } => {
                write!(f, "{priority} {weight} {port} {target}")
            }
            Value::Caa { flags, tag, value } => write!(f, "{flags} {tag} \"{value}\""),
            Value::Tlsa { usage, selector, matching_type, certificate } => {
                write!(f, "{usage} {selector} {matching_type} {certificate}")
            }
        }
    }
}

impl Value {
    /// Reads `text`, the data of a record of `kind` in its presentation format.
    fn parse(kind: Kind, text: &str) -> Result<Value, String> {
        let invalid = || format!("invalid {} record data `{text}`", name(kind));
        let words: Vec<&str> = text.split_whitespace().collect();
        let number = |word: &str| word.parse::<u16>().map_err(|_| invalid());
        let octet = |word: &str| word.parse::<u8>().map_err(|_| invalid());
        Ok(match (kind, words.as_slice()) {
            (Kind::A, _) => Value::A(text.trim().parse().map_err(|_| invalid())?),
            (Kind::Aaaa, _) => Value::Aaaa(text.trim().parse().map_err(|_| invalid())?),
            (Kind::Cname | Kind::Ns, [host]) => Value::Host(normal(host)),
            (Kind::Txt, _) => Value::Txt(text.to_owned()),
            (Kind::Mx, [preference, exchange]) => {
                Value::Mx { preference: number(preference)?, exchange: normal(exchange) }
            }
            (Kind::Srv, [priority, weight, port, target]) => Value::Srv {
                priority: number(priority)?,
                weight: number(weight)?,
                port: number(port)?,
                target: normal(target),
            },
            (Kind::Caa, [flags, tag, ..]) => {
                let value = text.trim().splitn(3, char::is_whitespace).nth(2).unwrap_or_default();
                Value::Caa {
                    flags: octet(flags)?,
                    tag: tag.to_ascii_lowercase(),
                    value: unquoted(value.trim()).unwrap_or_else(|| value.trim().to_owned()),
                }
            }
            (Kind::Tlsa, [usage, selector, matching_type, certificate @ ..]) if !certificate.is_empty() => {
                Value::Tlsa {
                    usage: octet(usage)?,
                    selector: octet(selector)?,
                    matching_type: octet(matching_type)?,
                    certificate: certificate.concat().to_ascii_lowercase(),
                }
            }
            _ => return Err(invalid()),
        })
    }

    /// Reads the data of `held`, a record of `kind` as Cloudflare holds it.
    fn held(kind: Kind, held: &DnsRecord) -> Option<Value> {
        let data = held.data.as_ref();
        Some(match kind {
            Kind::Txt => Value::Txt(text(&held.content)),
            Kind::Mx => Value::Mx {
                preference: held.priority.unwrap_or_default(),
                exchange: normal(&held.content),
            },
            Kind::Srv => match data {
                Some(Data { priority, weight: Some(weight), port: Some(port), target: Some(target), .. }) => {
                    Value::Srv {
                        priority: priority.or(held.priority).unwrap_or_default(),
                        weight: *weight,
                        port: *port,
                        target: normal(target),
                    }
                }
                _ => Value::parse(kind, &format!("{} {}", held.priority?, held.content)).ok()?,
            },
            Kind::Caa => match data {
                Some(Data { flags: Some(flags), tag: Some(tag), value: Some(value), .. }) => {
                    Value::Caa { flags: *flags, tag: tag.to_ascii_lowercase(), value: value.clone() }
                }
                _ => Value::parse(kind, &held.content).ok()?,
            },
            Kind::Tlsa => match data {
                Some(Data {
                    usage: Some(usage),
                    selector: Some(selector),
                    matching_type: Some(matching_type),
                    certificate: Some(certificate),
                    ..
                }) => Value::Tlsa {
                    usage: *usage,
                    selector: *selector,
                    matching_type: *matching_type,
                    certificate: certificate.to_ascii_lowercase(),
                },
                _ => Value::parse(kind, &held.content).ok()?,
            },
            Kind::A | Kind::Aaaa | Kind::Cname | Kind::Ns => Value::parse(kind, &held.content).ok()?,
        })
    }

    /// Returns the data's fields as Cloudflare writes them: content, priority and data.
    fn fields(&self) -> (Option<String>, Option<u16>, Option<Data>) {
        match self {
            Value::Mx { preference, exchange } => (Some(exchange.clone()), Some(*preference), None),
            Value::Srv { priority, weight, port, target } => {
                let data = Data {
                    priority: Some(*priority),
                    weight: Some(*weight),
                    port: Some(*port),
                    target: Some(target.clone()),
                    ..Data::default()
                };
                (None, None, Some(data))
            }
            Value::Caa { flags, tag, value } => {
                let data = Data {
                    flags: Some(*flags),
                    tag: Some(tag.clone()),
                    value: Some(value.clone()),
                    ..Data::default()
                };
                (None, None, Some(data))
            }
            Value::Tlsa { usage, selector, matching_type, certificate } => {
                let data = Data {
                    usage: Some(*usage),
                    selector: Some(*selector),
                    matching_type: Some(*matching_type),
                    certificate: Some(certificate.clone()),
                    ..Data::default()
                };
                (None, None, Some(data))
            }
            Value::A(_) | Value::Aaaa(_) | Value::Host(_) | Value::Txt(_) => (Some(self.to_string()), None, None),
        }
    }
}

/// Returns the type's name, as Cloudflare names it.
pub(crate) fn name(kind: Kind) -> &'static str {
    match kind {
        Kind::A => "A",
        Kind::Aaaa => "AAAA",
        Kind::Caa => "CAA",
        Kind::Cname => "CNAME",
        Kind::Mx => "MX",
        Kind::Ns => "NS",
        Kind::Srv => "SRV",
        Kind::Tlsa => "TLSA",
        Kind::Txt => "TXT",
    }
}

/// Returns the type of Cloudflare's name, where locket states records of it.
fn kind(name: &str) -> Option<Kind> {
    Some(match name {
        "A" => Kind::A,
        "AAAA" => Kind::Aaaa,
        "CAA" => Kind::Caa,
        "CNAME" => Kind::Cname,
        "MX" => Kind::Mx,
        "NS" => Kind::Ns,
        "SRV" => Kind::Srv,
        "TLSA" => Kind::Tlsa,
        "TXT" => Kind::Txt,
        _ => return None,
    })
}

/// Returns a DNS name as records are compared: in Punycode, lower case, without a trailing
/// dot; the root as `.`.
fn normal(name: &str) -> String {
    let name = name.trim_end_matches('.');
    if name.is_empty() {
        return ".".into();
    }
    idna::domain_to_ascii_cow(name.as_bytes(), idna::AsciiDenyList::EMPTY)
        .map_or_else(|_| name.to_ascii_lowercase(), Cow::into_owned)
}

/// Returns the text of quoted character strings, `"a" "b"` as `ab`, or `None` where `content`
/// is not a sequence of quoted strings.
fn unquoted(content: &str) -> Option<String> {
    let mut chars = content.trim().chars().peekable();
    if chars.peek() != Some(&'"') {
        return None;
    }
    let mut text = String::new();
    while chars.peek().is_some() {
        if chars.next() != Some('"') {
            return None;
        }
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => text.push(chars.next()?),
                other => text.push(other),
            }
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
    }
    Some(text)
}

/// Returns a TXT record's text: its quoted strings joined, or its content where unquoted.
fn text(content: &str) -> String {
    unquoted(content).unwrap_or_else(|| content.to_owned())
}

/// Returns `record` in its canonical form.
///
/// # Errors
///
/// [`Failure::Refused`] where its data is not of its type.
pub(crate) fn canonical(record: &Record) -> Result<Record, Failure> {
    let value = Value::parse(record.kind, &record.value).map_err(Failure::Refused)?;
    Ok(Record { name: normal(&record.name), kind: record.kind, value: value.to_string() })
}

/// Returns `held` as a record, where it is of a type locket states.
pub(crate) fn held(held: &DnsRecord) -> Option<Record> {
    let kind = kind(&held.kind)?;
    let value = Value::held(kind, held)?;
    Some(Record { name: normal(&held.name), kind, value: value.to_string() })
}

/// Returns `record`, in its canonical form, as a creation or change writes it, marked `mark`.
///
/// # Errors
///
/// [`Failure::Refused`] where its data is not of its type.
pub(crate) fn write(record: &Record, mark: &str) -> Result<WriteRecord, Failure> {
    let value = Value::parse(record.kind, &record.value).map_err(Failure::Refused)?;
    let (content, priority, data) = value.fields();
    Ok(WriteRecord {
        kind: name(record.kind),
        name: record.name.clone(),
        ttl: 1,
        content,
        priority,
        data,
        comment: mark.to_owned(),
    })
}

/// Returns the zone of `zones` that holds `name`: the one of the longest name that is `name` or
/// a suffix of it.
pub(crate) fn zone<'z>(zones: &'z [Zone], name: &str) -> Option<&'z Zone> {
    zones
        .iter()
        .filter(|zone| {
            let zone = normal(&zone.name);
            name == zone || name.strip_suffix(&zone).is_some_and(|label| label.ends_with('.'))
        })
        .max_by_key(|zone| zone.name.len())
}

/// Returns the records of `records` marked `mark`.
pub(crate) fn marked(records: &[DnsRecord], mark: &str) -> Vec<Record> {
    records
        .iter()
        .filter(|record| record.comment.as_deref() == Some(mark))
        .filter_map(held)
        .collect()
}

/// Returns the changes that make zones `zones`, which hold `held` of the locket's records, hold
/// `stated`.
///
/// A record of the type and name of a held one is an update of it.
///
/// # Errors
///
/// [`Failure::Refused`] where a stated record's data is not of its type, or no zone holds its
/// name.
pub(crate) fn plan(stated: &[Record], zones: &[Zone], held: Vec<Record>) -> Result<Vec<Change<Record>>, Failure> {
    let mut canonical_records: Vec<Record> = Vec::with_capacity(stated.len());
    for record in stated {
        let record = canonical(record)?;
        if zone(zones, &record.name).is_none() {
            return Err(Failure::Refused(format!("no zone of the account holds `{}`", record.name)));
        }
        if !canonical_records.contains(&record) {
            canonical_records.push(record);
        }
    }
    Ok(provider::diff(
        canonical_records,
        held,
        |record| (record.name.clone(), record.kind),
        |held, stated| held == stated,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, kind: Kind, value: &str) -> Record {
        Record { name: name.into(), kind, value: value.into() }
    }

    fn cloudflare(kind: &str, name: &str, content: &str, priority: Option<u16>, data: Option<Data>) -> DnsRecord {
        DnsRecord {
            id: "id".into(),
            kind: kind.into(),
            name: name.into(),
            content: content.into(),
            priority,
            data,
            comment: Some("locket home".into()),
        }
    }

    // Data is compared in its canonical form, whatever its case, dots, quoting and notation.
    #[test]
    fn records_are_compared_canonically() {
        let form = |name, kind, value| canonical(&record(name, kind, value)).expect("a record");
        assert_eq!(form("Mail.Example.com.", Kind::Mx, "10  Mx.Example.com."), record("mail.example.com", Kind::Mx, "10 mx.example.com"));
        assert_eq!(form("x.example.com", Kind::Aaaa, "2001:DB8:0::1").value, "2001:db8::1");
        assert_eq!(form("bücher.example", Kind::A, "192.0.2.1").name, "xn--bcher-kva.example");
        assert_eq!(form("example.com", Kind::Caa, "0 ISSUE letsencrypt.org").value, "0 issue \"letsencrypt.org\"");
        assert_eq!(form("example.com", Kind::Tlsa, "3 1 1 AB cd").value, "3 1 1 abcd");
        assert_eq!(form("_dmarc.example.com", Kind::Txt, "v=DMARC1; p=reject").name, "_dmarc.example.com");
        assert!(matches!(canonical(&record("x", Kind::A, "nowhere")), Err(Failure::Refused(_))));
        assert!(matches!(canonical(&record("x", Kind::Mx, "mail.example.com")), Err(Failure::Refused(_))));
    }

    // A held record reads in the canonical form its stated data has.
    #[test]
    fn held_records_read_as_stated() {
        let mx = cloudflare("MX", "example.com", "Mail.example.com", Some(10), None);
        assert_eq!(held(&mx), Some(record("example.com", Kind::Mx, "10 mail.example.com")));
        let txt = cloudflare("TXT", "example.com", "\"v=spf1 \" \"-all\"", None, None);
        assert_eq!(held(&txt), Some(record("example.com", Kind::Txt, "v=spf1 -all")));
        let srv = Data { priority: Some(10), weight: Some(1), port: Some(5060), target: Some("sip.example.com".into()), ..Data::default() };
        let srv = cloudflare("SRV", "_sip._tcp.example.com", "1 5060 sip.example.com", Some(10), Some(srv));
        assert_eq!(held(&srv), Some(record("_sip._tcp.example.com", Kind::Srv, "10 1 5060 sip.example.com")));
        assert_eq!(held(&cloudflare("PTR", "1.2.0.192.in-addr.arpa", "example.com", None, None)), None);
    }

    // A record writes as Cloudflare's fields: an MX record's preference as its priority, an
    // SRV record's components as its data.
    #[test]
    fn records_write_as_cloudflares_fields() {
        let mx = write(&record("example.com", Kind::Mx, "10 mail.example.com"), "locket home").expect("a write");
        assert_eq!((mx.content.as_deref(), mx.priority, mx.data), (Some("mail.example.com"), Some(10), None));
        let srv = write(&record("_sip._tcp.example.com", Kind::Srv, "10 1 5060 sip.example.com"), "locket home")
            .expect("a write");
        assert_eq!(srv.content, None);
        assert_eq!(srv.data.and_then(|data| data.port), Some(5060));
        assert_eq!(srv.comment, "locket home");
    }

    #[test]
    fn a_name_is_in_the_zone_of_its_longest_suffix() {
        let zones = [
            Zone { id: "1".into(), name: "example.com".into() },
            Zone { id: "2".into(), name: "dev.example.com".into() },
            Zone { id: "3".into(), name: "ample.com".into() },
        ];
        let id = |name| zone(&zones, name).map(|zone| zone.id.as_str());
        assert_eq!(id("example.com"), Some("1"));
        assert_eq!(id("mail.example.com"), Some("1"));
        assert_eq!(id("a.dev.example.com"), Some("2"));
        assert_eq!(id("other.org"), None);
    }

    // Only the records the locket marks are held; a stated record of a held one's type and
    // name updates it, one of no zone refuses the plan.
    #[test]
    fn a_plan_changes_the_lockets_records() {
        let zones = [Zone { id: "1".into(), name: "example.com".into() }];
        let mut other = cloudflare("A", "www.example.com", "192.0.2.9", None, None);
        other.comment = None;
        let records = [
            cloudflare("A", "www.example.com", "192.0.2.1", None, None),
            cloudflare("TXT", "old.example.com", "gone", None, None),
            other,
        ];
        let held = marked(&records, "locket home");
        assert_eq!(held.len(), 2);
        let stated = [record("www.example.com", Kind::A, "192.0.2.2"), record("new.example.com.", Kind::A, "192.0.2.3")];
        assert_eq!(
            plan(&stated, &zones, held),
            Ok(vec![
                Change::Update {
                    from: record("www.example.com", Kind::A, "192.0.2.1"),
                    to: record("www.example.com", Kind::A, "192.0.2.2"),
                },
                Change::Create(record("new.example.com", Kind::A, "192.0.2.3")),
                Change::Delete(record("old.example.com", Kind::Txt, "gone")),
            ])
        );
        assert_eq!(
            plan(&[record("other.org", Kind::A, "192.0.2.1")], &zones, Vec::new()),
            Err(Failure::Refused("no zone of the account holds `other.org`".into()))
        );
    }
}
