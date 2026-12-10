//! The DNS records of a zone: a record's canonical form, how Cloudflare holds and writes it, and
//! how a plan shows it.
//!
//! A record is compared in its canonical form: its name and any host name in its data in
//! Punycode, lower case, without a trailing dot; an address in its standard notation; a TXT
//! record as its text, whatever its quoting; CAA data with its value quoted; TLSA data in lower
//! case hexadecimal.

use std::borrow::Cow;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::dns::{KIND, Kind, Record};
use locket::schema::{Error, Result};

use crate::wire::{Data, DnsRecord, WriteRecord};

/// A record's data, by its type.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    /// The host name of a CNAME or NS record.
    Host(String),
    Txt(String),
    Mx {
        preference: u16,
        exchange: String,
    },
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: String,
    },
    Caa {
        flags: u8,
        tag: String,
        value: String,
    },
    Tlsa {
        usage: u8,
        selector: u8,
        matching_type: u8,
        certificate: String,
    },
}

impl fmt::Display for Value {
    /// Writes the data in its type's presentation format.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::A(address) => write!(f, "{address}"),
            Value::Aaaa(address) => write!(f, "{address}"),
            Value::Host(host) | Value::Txt(host) => f.write_str(host),
            Value::Mx {
                preference,
                exchange,
            } => write!(f, "{preference} {exchange}"),
            Value::Srv {
                priority,
                weight,
                port,
                target,
            } => {
                write!(f, "{priority} {weight} {port} {target}")
            }
            Value::Caa { flags, tag, value } => write!(f, "{flags} {tag} \"{value}\""),
            Value::Tlsa {
                usage,
                selector,
                matching_type,
                certificate,
            } => {
                write!(f, "{usage} {selector} {matching_type} {certificate}")
            }
        }
    }
}

impl Value {
    /// Reads `text`, the data of a record of `kind` in its presentation format.
    fn parse(kind: Kind, text: &str) -> Result<Value> {
        let invalid = || Error::Reject(format!("invalid {kind} record data `{text}`"));
        let words: Vec<&str> = text.split_whitespace().collect();
        let number = |word: &str| word.parse::<u16>().map_err(|_| invalid());
        let octet = |word: &str| word.parse::<u8>().map_err(|_| invalid());
        Ok(match (kind, words.as_slice()) {
            (Kind::A, _) => Value::A(text.trim().parse().map_err(|_| invalid())?),
            (Kind::Aaaa, _) => Value::Aaaa(text.trim().parse().map_err(|_| invalid())?),
            (Kind::Cname | Kind::Ns, [host]) => Value::Host(normal(host)),
            (Kind::Txt, _) => Value::Txt(text.to_owned()),
            (Kind::Mx, [preference, exchange]) => Value::Mx {
                preference: number(preference)?,
                exchange: normal(exchange),
            },
            (Kind::Srv, [priority, weight, port, target]) => Value::Srv {
                priority: number(priority)?,
                weight: number(weight)?,
                port: number(port)?,
                target: normal(target),
            },
            (Kind::Caa, [flags, tag, ..]) => {
                let value = text
                    .trim()
                    .splitn(3, char::is_whitespace)
                    .nth(2)
                    .unwrap_or_default();
                Value::Caa {
                    flags: octet(flags)?,
                    tag: tag.to_ascii_lowercase(),
                    value: unquoted(value.trim()).unwrap_or_else(|| value.trim().to_owned()),
                }
            }
            (Kind::Tlsa, [usage, selector, matching_type, certificate @ ..])
                if !certificate.is_empty() =>
            {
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
                Some(Data {
                    priority,
                    weight: Some(weight),
                    port: Some(port),
                    target: Some(target),
                    ..
                }) => Value::Srv {
                    priority: priority.or(held.priority).unwrap_or_default(),
                    weight: *weight,
                    port: *port,
                    target: normal(target),
                },
                _ => Value::parse(kind, &format!("{} {}", held.priority?, held.content)).ok()?,
            },
            Kind::Caa => match data {
                Some(Data {
                    flags: Some(flags),
                    tag: Some(tag),
                    value: Some(value),
                    ..
                }) => Value::Caa {
                    flags: *flags,
                    tag: tag.to_ascii_lowercase(),
                    value: value.clone(),
                },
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
            Kind::A | Kind::Aaaa | Kind::Cname | Kind::Ns => {
                Value::parse(kind, &held.content).ok()?
            }
        })
    }

    /// Returns the data's fields as Cloudflare writes them: content, priority and data.
    fn fields(&self) -> (Option<String>, Option<u16>, Option<Data>) {
        match self {
            Value::Mx {
                preference,
                exchange,
            } => (Some(exchange.clone()), Some(*preference), None),
            Value::Srv {
                priority,
                weight,
                port,
                target,
            } => {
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
            Value::Tlsa {
                usage,
                selector,
                matching_type,
                certificate,
            } => {
                let data = Data {
                    usage: Some(*usage),
                    selector: Some(*selector),
                    matching_type: Some(*matching_type),
                    certificate: Some(certificate.clone()),
                    ..Data::default()
                };
                (None, None, Some(data))
            }
            Value::A(_) | Value::Aaaa(_) | Value::Host(_) | Value::Txt(_) => {
                (Some(self.to_string()), None, None)
            }
        }
    }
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
/// [`Error::Reject`] where its data is not of its type.
pub(crate) fn canonical(record: &Record) -> Result<Record> {
    let value = Value::parse(record.kind, &record.value)?;
    Ok(Record {
        name: normal(&record.name),
        kind: record.kind,
        value: value.to_string(),
    })
}

/// Returns `held` as a record, where it is of a type locket states.
pub(crate) fn held(held: &DnsRecord) -> Option<Record> {
    let kind = held.kind.parse().ok()?;
    let value = Value::held(kind, held)?;
    Some(Record {
        name: normal(&held.name),
        kind,
        value: value.to_string(),
    })
}

/// Returns whether the locket `locket` made `held`: its comment is the locket's owner text.
pub(crate) fn owned(held: &DnsRecord, locket: &Id<Locket>) -> bool {
    (held.comment.as_deref()).is_some_and(|comment| provider::is_owner(comment, locket))
}

/// Returns whether Cloudflare holds `held` as `record`, in its canonical form, owned by the
/// locket `locket`.
pub(crate) fn is(held: &DnsRecord, record: &Record, locket: &Id<Locket>) -> bool {
    owned(held, locket) && self::held(held).as_ref() == Some(record)
}

/// Returns `record`, in its canonical form, as a creation or change writes it, owned `mark`.
///
/// # Errors
///
/// [`Error::Reject`] where its data is not of its type.
pub(crate) fn write(record: &Record, mark: &str) -> Result<WriteRecord> {
    let value = Value::parse(record.kind, &record.value)?;
    let (content, priority, data) = value.fields();
    Ok(WriteRecord {
        kind: record.kind.as_str(),
        name: record.name.clone(),
        ttl: 1,
        content,
        priority,
        data,
        comment: mark.to_owned(),
    })
}

/// Returns whether the zone `zone` holds `name`: it is the zone's name, or ends with it after a
/// dot.
pub(crate) fn within(zone: &str, name: &str) -> bool {
    let zone = normal(zone);
    name == zone
        || name
            .strip_suffix(&zone)
            .is_some_and(|label| label.ends_with('.'))
}

/// Returns `record` as a plan shows it: the kind `record`, its name and type, and its data.
pub(crate) fn resource(record: &Record) -> Resource {
    Resource {
        kind: KIND.to_owned(),
        name: format!("{} {}", record.name, record.kind),
        state: record.value.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, kind: Kind, value: &str) -> Record {
        Record {
            name: name.into(),
            kind,
            value: value.into(),
        }
    }

    /// Returns the id of the locket `home`: RFC 8032's first public key.
    fn home() -> Id<Locket> {
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .expect("RFC 8032's public key")
    }

    /// Returns the mark of the locket `work`, whose id is RFC 8032's second public key.
    fn work() -> String {
        let id: Id<Locket> = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"
            .parse()
            .expect("RFC 8032's public key");
        provider::owner(&id)
    }

    /// Returns a record as Cloudflare holds it, owned by the locket `home`.
    fn cloudflare(
        kind: &str,
        name: &str,
        content: &str,
        priority: Option<u16>,
        data: Option<Data>,
    ) -> DnsRecord {
        DnsRecord {
            id: "id".into(),
            kind: kind.into(),
            name: name.into(),
            content: content.into(),
            priority,
            data,
            comment: Some(provider::owner(&home())),
        }
    }

    // Data is compared in its canonical form, whatever its case, dots, quoting and notation.
    #[test]
    fn records_are_compared_canonically() {
        let form = |name, kind, value| canonical(&record(name, kind, value)).expect("a record");
        assert_eq!(
            form("Mail.Example.org.", Kind::Mx, "10  Mx.Example.org."),
            record("mail.example.org", Kind::Mx, "10 mx.example.org")
        );
        assert_eq!(
            form("x.example.org", Kind::Aaaa, "2001:DB8:0::1").value,
            "2001:db8::1"
        );
        assert_eq!(
            form("bücher.example", Kind::A, "192.0.2.1").name,
            "xn--bcher-kva.example"
        );
        assert_eq!(
            form("example.org", Kind::Caa, "0 ISSUE letsencrypt.org").value,
            "0 issue \"letsencrypt.org\""
        );
        assert_eq!(
            form("example.org", Kind::Tlsa, "3 1 1 AB cd").value,
            "3 1 1 abcd"
        );
        assert_eq!(
            form("_dmarc.example.org", Kind::Txt, "v=DMARC1; p=reject").name,
            "_dmarc.example.org"
        );
        assert!(matches!(
            canonical(&record("x", Kind::A, "nowhere")),
            Err(Error::Reject(_))
        ));
        assert!(matches!(
            canonical(&record("x", Kind::Mx, "mail.example.org")),
            Err(Error::Reject(_))
        ));
    }

    // A held record reads in the canonical form its stated data has.
    #[test]
    fn held_records_read_as_stated() {
        let mx = cloudflare("MX", "example.org", "Mail.example.org", Some(10), None);
        assert_eq!(
            held(&mx),
            Some(record("example.org", Kind::Mx, "10 mail.example.org"))
        );
        let txt = cloudflare("TXT", "example.org", "\"v=spf1 \" \"-all\"", None, None);
        assert_eq!(
            held(&txt),
            Some(record("example.org", Kind::Txt, "v=spf1 -all"))
        );
        let srv = Data {
            priority: Some(10),
            weight: Some(1),
            port: Some(5060),
            target: Some("sip.example.org".into()),
            ..Data::default()
        };
        let srv = cloudflare(
            "SRV",
            "_sip._tcp.example.org",
            "1 5060 sip.example.org",
            Some(10),
            Some(srv),
        );
        assert_eq!(
            held(&srv),
            Some(record(
                "_sip._tcp.example.org",
                Kind::Srv,
                "10 1 5060 sip.example.org"
            ))
        );
        assert_eq!(
            held(&cloudflare(
                "PTR",
                "1.2.0.192.in-addr.arpa",
                "example.org",
                None,
                None
            )),
            None
        );
    }

    // A record writes as Cloudflare's fields: an MX record's preference as its priority, an
    // SRV record's components as its data.
    #[test]
    fn records_write_as_cloudflares_fields() {
        let mark = provider::owner(&home());
        let mx = write(
            &record("example.org", Kind::Mx, "10 mail.example.org"),
            &mark,
        )
        .expect("a write");
        assert_eq!(
            (mx.content.as_deref(), mx.priority, mx.data),
            (Some("mail.example.org"), Some(10), None)
        );
        let srv = write(
            &record(
                "_sip._tcp.example.org",
                Kind::Srv,
                "10 1 5060 sip.example.org",
            ),
            &mark,
        )
        .expect("a write");
        assert_eq!(srv.content, None);
        assert_eq!(srv.data.and_then(|data| data.port), Some(5060));
        assert_eq!(srv.comment, mark);
    }

    #[test]
    fn a_name_is_within_its_zone_or_below_it() {
        assert!(within("example.org", "example.org"));
        assert!(within("Example.org.", "mail.example.org"));
        assert!(!within("example.org", "ample.org"));
        assert!(!within("example.org", "other.example"));
    }

    // Only the records the locket marks are its own, those whose mark names a host after the id
    // among them; another locket's, or one with no mark, is not.
    #[test]
    fn a_record_is_the_locket_s_by_its_mark() {
        let www = cloudflare("A", "www.example.org", "192.0.2.1", None, None);
        assert!(owned(&www, &home()));
        let mut mail = www.clone();
        mail.comment = Some(format!("{} mail", provider::owner(&home())));
        assert!(owned(&mail, &home()));
        for comment in [Some(work()), Some("locket home".into()), None] {
            let mut theirs = www.clone();
            theirs.comment = comment;
            assert!(!owned(&theirs, &home()));
        }
        let stated = record("www.example.org", Kind::A, "192.0.2.1");
        assert!(is(&www, &stated, &home()));
        assert_eq!(
            resource(&stated),
            Resource {
                kind: "record".into(),
                name: "www.example.org A".into(),
                state: "192.0.2.1".into(),
            }
        );
    }
}
