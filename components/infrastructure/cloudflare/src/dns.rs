//! The DNS records of a zone: the canonical form of a record, the form in which Cloudflare stores
//! and writes it, and how a plan displays it.
//!
//! Records are compared in canonical form. The name and any host name in the data are in
//! Punycode, lower case, without a trailing dot. An address is in its standard notation. A TXT
//! record is its text, regardless of quoting. CAA data has its value quoted. TLSA data is in
//! lower case hexadecimal.

use std::borrow::Cow;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::dns::{KIND, Kind, Record};
use locket::schema::{Error, Result};

use crate::wire::{Data, DnsRecord, WriteRecord};

/// The data of a record, with one variant per record type.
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
    /// Writes the data in the presentation format of its type.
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
    /// Parses `text`, the data of a record of type `kind` in presentation format.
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

    /// Reads the data of `held`, a record of type `kind` as Cloudflare stores it.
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

    /// Returns the content, priority and data fields that Cloudflare expects for this data.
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

/// Returns a DNS name in the form used to compare records: Punycode, lower case, without a
/// trailing dot. The root is returned as `.`.
fn normal(name: &str) -> String {
    let name = name.trim_end_matches('.');
    if name.is_empty() {
        return ".".into();
    }
    idna::domain_to_ascii_cow(name.as_bytes(), idna::AsciiDenyList::EMPTY)
        .map_or_else(|_| name.to_ascii_lowercase(), Cow::into_owned)
}

/// Returns the text of quoted character strings, `"a" "b"` as `ab`, or `None` if `content` is
/// not a sequence of quoted strings.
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

/// Returns the text of a TXT record: its quoted strings joined, or its content if unquoted.
fn text(content: &str) -> String {
    unquoted(content).unwrap_or_else(|| content.to_owned())
}

/// Returns `record` in canonical form.
///
/// # Errors
///
/// [`Error::Reject`] if the record's data does not match its type.
pub(crate) fn canonical(record: &Record) -> Result<Record> {
    let value = Value::parse(record.kind, &record.value)?;
    Ok(Record {
        name: normal(&record.name),
        kind: record.kind,
        value: value.to_string(),
    })
}

/// Returns `held` as a record, or `None` if its type is not one that locket can declare.
pub(crate) fn held(held: &DnsRecord) -> Option<Record> {
    let kind = held.kind.parse().ok()?;
    let value = Value::held(kind, held)?;
    Some(Record {
        name: normal(&held.name),
        kind,
        value: value.to_string(),
    })
}

/// Returns whether the locket `locket` created `held`, that is, whether its comment is the
/// locket's owner text.
pub(crate) fn owned(held: &DnsRecord, locket: &Id<Locket>) -> bool {
    (held.comment.as_deref()).is_some_and(|comment| infrastructure::is_owner(comment, locket))
}

/// Returns whether `held` is owned by the locket `locket` and equals `record` in canonical form.
pub(crate) fn is(held: &DnsRecord, record: &Record, locket: &Id<Locket>) -> bool {
    owned(held, locket) && self::held(held).as_ref() == Some(record)
}

/// Returns `record` in canonical form, as written by a create or a change, with `mark` as its
/// owner comment.
///
/// # Errors
///
/// [`Error::Reject`] if the record's data does not match its type.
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

/// Returns whether `name` is in the zone `zone`, that is, whether it equals the zone's name or
/// ends with it after a dot.
pub(crate) fn within(zone: &str, name: &str) -> bool {
    let zone = normal(zone);
    name == zone
        || name
            .strip_suffix(&zone)
            .is_some_and(|label| label.ends_with('.'))
}

/// Returns `record` as a plan displays it: the kind `record`, the record's name and type, and
/// its data.
pub(crate) fn resource(record: &Record) -> Resource {
    Resource {
        kind: KIND.to_owned(),
        name: format!("{} {}", record.name, record.kind),
        state: Some(record.value.clone()),
    }
}
